//! Ultimates the client equips (mechanic "equipped-timed"), such as Aegis: the server
//! acknowledges the client's predicted equipment graph, starts its child graph, confirms
//! the local object prediction (the Aegis dome), drains the charge and ends the use.

use anyhow::Context;

use crate::build::Build;
use crate::content::{self, AreaHeal, DeployedField, EquippedTimed, FieldEffect, Lockout, Mechanic};
use crate::game::object_state;
use crate::wire::{Id, IdTable, Writer};

use super::{Argument, ObjectRequest, StartRequest};

#[path = "flash_shield.rs"]
pub mod flash_shield;
#[allow(unused_imports)]
pub use flash_shield::{FlashPulse, FlashShield, FlashShieldConfig, FlashShieldProtection, FlashShieldSidearm};

/// A running skill of the mechanic "deployed-field". The client's own start runs its graph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub instance: Id,
    item_type: Id,
    position: [f32; 3],
    deploy_at: u64,
    deployed: bool,
    until: u64,
    field: DeployedField,
    next_damage: u64,
    object: Option<object_state::WorldSkillObject>,
    /// Damage hostile fire has dealt to the object (Drone Swarm's spike).
    object_damage: f32,
}

impl Field {
    /// The granted skill's item instance, type and mechanic when the client deployed it. The
    /// deployment data stays the client's; the server builds its own.
    pub fn matches(request: &StartRequest, skills: [(Id, Id); 2]) -> Option<(Id, Id, DeployedField)> {
        skills.into_iter().find_map(|(item, item_type)| {
            let Some(Mechanic::DeployedField(field)) = content::get().ability(item_type)?.mechanic else { return None };
            (request.scripts == [field.deploy_script, field.equip_script, field.equip_script]
                && request.flags == field.flags && !request.reused_instance)
                .then_some((item, item_type, field))
        })
    }

    pub fn accepted(item_type: Id, field: DeployedField, instance: Id, position: [f32; 3], now: u64) -> Self {
        let (deploy_at, deployed) = match field.effect {
            FieldEffect::Healing { activation, .. } => (now + activation.timeout_ms, false),
            FieldEffect::Damage { activation: Some(activation), .. } => (now + activation.timeout_ms, false),
            FieldEffect::Damage { activation: None, .. } => (now, true),
            FieldEffect::Shield { .. } | FieldEffect::Lockout { .. } | FieldEffect::Timed { .. } | FieldEffect::ShockPunch { .. } => (now, true),
        };
        Self { instance, item_type, position, deploy_at, deployed, until: deploy_at + field.duration_ms, field,
            next_damage: deploy_at, object: None, object_damage: 0. }
    }

    /// Resources the deployment's start references, in announcement order.
    pub fn resources(self) -> [Id; 2] {
        [self.field.deploy_script, self.field.equip_script]
    }

    pub fn start(self, actor: Id, instance: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        let [x, y, z] = self.position;
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, HitSurfaceNormal = 0 0 0, ThrowId = 0, \
            TimeLeftMS = 0, TrajectoryDirectionOnEnd = 0 0 0, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Quick\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
            myInitialOrientation = 0 0 0, myOvercooked = false, myTimedOut = false, }}", self.item_type.to_guid());
        let equip = self.field.equip_script;
        let mut frames = StartRequest { actor, scripts: [self.field.deploy_script, equip, equip], instance,
            arguments: vec![Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: self.field.flags, reused_instance: false }.message(ids, build);
        // Observers run the same graph, so they need the server branch's positions too.
        for variable in self.field.spawn_position.into_iter().flat_map(|spawn| spawn.variables) {
            frames.extend(super::sync_vec3(build, actor, instance, variable, self.position, ids));
        }
        frames
    }

    pub fn expired(self, now: u64) -> bool { now >= self.until }

    pub fn deployed(self) -> bool { self.deployed }
    pub fn deploy_at(self) -> u64 { self.deploy_at }
    pub fn deploy_node(self) -> Option<i32> {
        match self.field.effect {
            FieldEffect::Healing { activation, .. } | FieldEffect::Damage { activation: Some(activation), .. } => Some(activation.deploy_node),
            _ => None,
        }
    }
    pub fn item_type(self) -> Id { self.item_type }

    /// The authored animation event ends protection and starts the field's lifetime.
    pub fn deploy(&mut self, now: u64) -> bool {
        if self.deployed { return false; }
        self.deployed = true;
        self.until = now.min(self.deploy_at) + self.field.duration_ms;
        true
    }

    /// Updates a pending healing field's position while the owner is still in the deploy animation
    /// (the client places Medico Supremo where the slam finishes, not where the key was pressed).
    pub fn track_pending_position(&mut self, position: [f32; 3]) {
        if !self.deployed && matches!(self.field.effect, FieldEffect::Healing { .. }) {
            self.position = position;
        }
    }

    pub fn minimum_health(self, maximum: f32, now: u64) -> f32 {
        if self.deployed || now >= self.deploy_at { return 0.; }
        let FieldEffect::Healing { activation, area_heal, .. } = self.field.effect else { return 0.; };
        maximum + area_heal.health_bonus.map_or(0, |bonus| bonus.amount) as f32
            - activation.minimum_health_margin as f32
    }

    pub fn stop(self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        let mut frames = super::stop(build, actor, self.instance, ids);
        if let Some(object) = self.object { frames.extend(object_state::remove_skill_object(build, object.object, ids)); }
        frames
    }

    pub fn charge(self) -> Option<i32> {
        if let FieldEffect::Damage { charge, .. } = self.field.effect { return charge; }
        let (FieldEffect::Healing { charge, .. } | FieldEffect::Lockout { charge, .. }) = self.field.effect else { return None; };
        Some(charge)
    }

    pub fn holds_shield(self) -> bool { matches!(self.field.effect, FieldEffect::Shield { .. }) }

    pub fn shield_part(self) -> Option<Id> {
        let FieldEffect::Shield { shield, .. } = self.field.effect else { return None; };
        Some(shield.body_part)
    }

    /// RShared_ShieldStateNetworkEvent: client handler 142426460 raises the shield on a remote
    /// agent and, on the owner, cancels the timer that otherwise lowers its local prediction
    /// after about 6 s.
    pub fn shield_raised(self, actor: Id, instance: Id, ids: &mut IdTable, build: &Build) -> Vec<u8> {
        let FieldEffect::Shield { shield, .. } = self.field.effect else { return Vec::new() };
        encode_shield_raised(actor, instance, shield.module, self.item_type, shield.health, self.field.equip_script, ids, build)
    }
    pub fn cooldown_ms(self) -> Option<u64> {
        if let FieldEffect::Damage { cooldown_ms, .. } = self.field.effect { return cooldown_ms; }
        let (FieldEffect::Shield { cooldown_ms, .. } | FieldEffect::Timed { cooldown_ms, .. } | FieldEffect::ShockPunch { cooldown_ms, .. }) = self.field.effect else { return None; };
        Some(cooldown_ms)
    }

    pub fn equip_script(self) -> Id { self.field.equip_script }

    /// The status that makes the graph undo what it changed in its user's client, if stopping it would not.
    pub fn cleanup_action(self) -> Option<Id> {
        if let FieldEffect::Timed { cleanup_action, .. } = self.field.effect { Some(cleanup_action) } else { None }
    }

    pub fn activation_wait_node(self) -> Option<i32> {
        let FieldEffect::Damage { activation: Some(activation), .. } = self.field.effect else { return None; };
        Some(activation.deploy_node)
    }

    pub fn object(self) -> Option<object_state::WorldSkillObject> { self.object }

    pub fn spawn_bot_object(&mut self, allocate: impl FnOnce() -> Id, owner: Id) -> Option<object_state::WorldSkillObject> {
        let FieldEffect::Damage { object: Some(kind), .. } = self.field.effect else { return None; };
        if !self.deployed || self.object.is_some() { return None; }
        let position = [self.position[0], self.position[1] + 0.01, self.position[2]];
        let object = object_state::WorldSkillObject { object: allocate(), owner, source: self.instance, kind,
            position, rotation: [0.; 3] };
        self.position = position;
        self.object = Some(object);
        Some(object)
    }

    /// Hostile fire on the field's object; its remaining health, for an object that has health.
    pub fn damage_object(&mut self, amount: f32) -> Option<f32> {
        let maximum = f32::from(self.object?.kind.health?);
        self.object_damage = (self.object_damage + amount.max(0.)).min(maximum);
        Some(maximum - self.object_damage)
    }

    pub fn accept_object(&mut self, request: &ObjectRequest, owner: Id) -> Option<object_state::WorldSkillObject> {
        let FieldEffect::Damage { object: Some(kind), .. } = self.field.effect else { return None; };
        if self.object.is_some() || request.source != self.instance || request.type_id != kind.type_id
            || request.node != kind.spawn_node || request.bound { return None; }
        // Drone Swarm's spike reports its position relative to the deployment ([0, 0.01, 0] in a capture), whose
        // DeployInfo transform is the user's position; the object state carries a world transform, so the offset
        // is added to the deployment (echoing the offset itself put the spike at the world origin for everyone).
        let relative = super::ballistic::distance([0.; 3], request.position) <= 3.;
        let position = if relative { std::array::from_fn(|axis| self.position[axis] + request.position[axis]) } else { request.position };
        if super::ballistic::distance(self.position, position) > 3. { return None; }
        let object = object_state::WorldSkillObject { object: request.object, owner, source: self.instance, kind,
            position, rotation: request.rotation };
        self.position = object.position;
        self.object = Some(object);
        Some(object)
    }

    pub fn take_area_damage(&mut self, now: u64) -> Option<(crate::content::AreaDamage, [f32; 3])> {
        let FieldEffect::Damage { area_damage, .. } = self.field.effect else { return None; };
        if !self.deployed || self.expired(now) || now < self.deploy_at + area_damage.delay_ms || now < self.next_damage { return None; }
        self.next_damage = now + area_damage.tick_ms;
        Some((area_damage, self.position))
    }

    pub fn take_shock_punch(&mut self, now: u64) -> Option<content::ShockPunch> {
        let FieldEffect::ShockPunch { shock_punch, .. } = self.field.effect else { return None; };
        if self.expired(now) || now < self.deploy_at + shock_punch.delay_ms { return None; }
        self.finish_shock_punch()
    }

    pub fn finish_shock_punch(&mut self) -> Option<content::ShockPunch> {
        let FieldEffect::ShockPunch { shock_punch, .. } = self.field.effect else { return None; };
        if self.next_damage == u64::MAX { return None; }
        self.next_damage = u64::MAX;
        Some(shock_punch)
    }

    pub fn ready(&mut self, now: u64) -> Option<i32> {
        let FieldEffect::Damage { activation: Some(activation), .. } = self.field.effect else { return None; };
        if self.deployed || now < self.deploy_at { return None; }
        self.deploy(now);
        Some(activation.deploy_node)
    }

    pub fn area_heal(self, now: u64) -> Option<(AreaHeal, u64, [f32; 3])> {
        if !self.deployed || self.expired(now) { return None; }
        let FieldEffect::Healing { area_heal, .. } = self.field.effect else { return None; };
        Some((area_heal, self.until - now, self.position))
    }

    /// The disrupting sweep and how far it has grown. It follows its user and, like the graph, ends with the use.
    pub fn lockout(self, now: u64) -> Option<(Lockout, f32)> {
        let FieldEffect::Lockout { lockout, .. } = self.field.effect else { return None; };
        if self.expired(now) { return None; }
        let elapsed = now.checked_sub(self.until - self.field.duration_ms + lockout.delay_ms)?;
        Some((lockout, lockout.radius * (elapsed as f32 / lockout.sweep_ms as f32).min(1.)))
    }
}

pub(super) fn encode_shield_raised(
    actor: Id,
    instance: Id,
    module: Id,
    item_type: Id,
    health: f32,
    equip_script: Id,
    ids: &mut IdTable,
    build: &Build,
) -> Vec<u8> {
    let Some(event) = build.events.shield_state else { return Vec::new() };
    let mut frames = crate::game::events::announce(build, ids, &[module, item_type, instance, equip_script]);
    let mut w = Writer::with_ids(ids);
    w.id(actor);
    w.boolean(true);
    w.boolean(false);
    w.int(0);
    w.int(0);
    w.id(module);
    w.id(instance);
    w.id(item_type);
    w.float(health);
    w.byte(0);
    w.id(equip_script);
    w.byte(0);
    w.float(health);
    w.boolean(false);
    frames.extend(w.into_message(event));
    frames
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EquippedSkill {
    pub item: Id,
    pub instance: Id,
    child: Id,
    /// Absent while waiting for the local prediction request.
    object: Option<Id>,
    started_at: Option<u64>,
    last_charge: i32,
    next_detection: u64,
    timed: EquippedTimed,
    projectile: Option<content::ProjectileWeapon>,
    shots: u32,
    last_shot: Option<u64>,
    health_updated: u64,
    health_ready: u64,
    /// A burst of accepted rounds is running (`fireWaits`).
    bursting: bool,
    /// Damage hostile fire has dealt to the object (the Aegis dome).
    object_damage: f32,
}

impl EquippedSkill {
    /// The granted ultimate when the observed graph is its equipment graph, without executing
    /// client scripts.
    pub fn matches(request: &StartRequest, skills: [(Id, Id); 2]) -> Option<(Id, EquippedTimed)> {
        skills.into_iter().find_map(|(item, item_type)| {
            let Some(Mechanic::EquippedTimed(timed)) = content::get().ability(item_type)?.mechanic else { return None };
            (request.scripts == [timed.equip_script, timed.equip_script, Id::NULL]
                && request.arguments.is_empty() && request.flags == 0 && !request.reused_instance)
                .then_some((item, timed))
        })
    }

    /// A round's trajectory or impact graph, started by the client for a projectile skill weapon.
    pub fn is_round_script(request: &StartRequest, skills: [(Id, Id); 2], build: &Build) -> bool {
        skills.into_iter().any(|(_, item_type)| build.projectile_weapons.get(&item_type)
            .is_some_and(|projectile| projectile.round_scripts.contains(&request.scripts[0])))
    }

    pub fn equip_script(self) -> Id { self.timed.equip_script }

    pub fn accepted(item: Id, instance: Id, timed: EquippedTimed, now: u64, child: Id) -> Self {
        Self { item, instance, child, object: None, started_at: (!timed.starts_on_fire).then_some(now), last_charge: timed.charge,
            next_detection: now + timed.detection.map_or(0, |detection| detection.interval_ms), timed, projectile: None, shots: 0, last_shot: None,
            health_updated: now, health_ready: now + timed.health_ammo.map_or(0, |ammo| ammo.heal_delay_ms), bursting: false,
            object_damage: 0. }
    }

    /// A use whose rounds the server flies (the build's `projectile_weapons`).
    pub fn with_projectile(self, projectile: Option<content::ProjectileWeapon>) -> Self {
        Self { projectile, ..self }
    }

    /// Resources the use's server events reference, in announcement order.
    pub fn resources(self) -> Vec<Id> {
        self.timed.object.map_or_else(Vec::new, |object| vec![object.script, self.child])
    }

    /// The client predicts the object after the child starts; on_object confirms its UID.
    pub fn spawn(self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        let Some(object) = self.timed.object else { return Vec::new() };
        let equip = self.timed.equip_script;
        // Native child graphs inherit their equipment resource for HUD lookup.
        StartRequest { actor, scripts: [object.script, equip, equip], instance: self.child,
            arguments: Vec::new(), flags: 0, reused_instance: false }.message(ids, build)
    }

    /// Adopt the local prediction into persistent state, so expiry removes that same object.
    pub fn on_object(&mut self, request: &ObjectRequest, actor: Id, ids: &mut IdTable, build: &Build) -> anyhow::Result<Option<Vec<u8>>> {
        let kind = self.timed.object.context("the active ultimate has no skill object")?;
        anyhow::ensure!(request.source == self.child && request.node == kind.spawn_node
            && request.type_id == kind.type_id && request.bound, "skill object does not match the active ultimate");
        if self.object == Some(request.object) { return Ok(None); }
        anyhow::ensure!(self.object.is_none(), "the active ultimate already has an object");
        anyhow::ensure!(ids.index(request.object).is_none(), "predicted skill-object ID is already in use");
        Ok(Some(self.attach(request.object, actor, ids, build)))
    }

    /// Attaches `object` to the ultimate's child graph in persistent state.
    pub fn attach(&mut self, object: Id, actor: Id, ids: &mut IdTable, build: &Build) -> Vec<u8> {
        let kind = self.timed.object.expect("only an ultimate with an object attaches one");
        let mut frames = crate::game::events::announce(build, ids, &[object]);
        frames.extend(object_state::attached_skill_object(build, object, &kind, actor, self.child, ids));
        self.object = Some(object);
        frames
    }

    pub fn object(self) -> Option<Id> { self.object }
    pub fn has_object(self) -> bool { self.timed.object.is_some() }

    /// Hostile fire on the confirmed object; its remaining health.
    pub fn damage_object(&mut self, amount: f32) -> Option<f32> {
        self.object?;
        let maximum = f32::from(self.timed.object?.health);
        self.object_damage = (self.object_damage + amount.max(0.)).min(maximum);
        Some(maximum - self.object_damage)
    }
    pub fn child(self) -> Id { self.child }

    /// Remote nodes request the server-owned object by source, rather than authorizing a second one.
    pub fn requested_object(self, request: &ObjectRequest, actor: Id, ids: &IdTable, build: &Build) -> anyhow::Result<Option<Vec<u8>>> {
        let kind = self.timed.object.context("the remote ultimate has no skill object")?;
        anyhow::ensure!(request.source == self.child && request.node == kind.spawn_node
            && request.type_id == kind.type_id, "skill object does not match the remote ultimate");
        Ok(self.object.map(|object| object_state::attached_skill_object(build, object, &kind, actor, self.child, ids)))
    }

    /// The start this use accepted, as `matches` requires it.
    pub fn start_request(self, actor: Id) -> StartRequest {
        StartRequest { actor, scripts: [self.timed.equip_script, self.timed.equip_script, Id::NULL], instance: self.instance,
            arguments: Vec::new(), flags: 0, reused_instance: false }
    }

    /// The same use under another client's graph instances, before its object exists.
    pub fn with_instances(self, instance: Id, child: Id) -> Self {
        Self { instance, child, object: None, ..self }
    }

    pub fn without_object(self) -> Self {
        Self { object: None, ..self }
    }

    /// The ultimate's full charge.
    pub fn charge(self) -> i32 { self.timed.charge }

    pub fn waiting_for_first_shot(self) -> bool { self.started_at.is_none() }

    pub fn expired(self, now: u64) -> bool {
        self.projectile.is_some_and(|projectile| self.shots >= projectile.rounds)
            || self.timed.duration_ms != 0 && self.started_at.is_some_and(|start| now.saturating_sub(start)
                + u64::from(self.shots) * self.projectile.map_or(0, |p| p.shot_elapsed_ms) >= self.timed.duration_ms)
    }

    /// Interruptions after ignition do not pause or restart the duration.
    pub fn fired(&mut self, now: u64) {
        self.started_at.get_or_insert(now);
        self.shots += 1;
        self.last_shot = Some(now);
    }

    /// The fire wait node to answer now: `started` once a burst's first round is accepted, `ended` once no
    /// round has followed for `BURST_GAP_MS` (1000 RPM fires every 60 ms; input batches arrive in clumps).
    pub fn fire_wait(&mut self, now: u64) -> Option<i32> {
        const BURST_GAP_MS: u64 = 250;
        let waits = self.timed.fire_waits?;
        let shooting = now.saturating_sub(self.last_shot?) <= BURST_GAP_MS;
        if shooting == self.bursting { return None; }
        self.bursting = shooting;
        Some(if shooting { waits.started } else { waits.ended })
    }

    pub fn unspent_charge(self) -> i32 {
        if self.started_at.is_none() || self.projectile.is_some() && self.shots == 0 { self.timed.charge } else { 0 }
    }

    pub fn flame(self) -> Option<content::Flame> { self.timed.flame }
    pub fn teleport(self) -> Option<content::Teleport> { self.timed.teleport }
    pub fn health_ammo(self) -> Option<content::HealthAmmo> { self.timed.health_ammo }

    pub fn spend_health(&mut self, now: u64, overheated: bool) {
        let ammo = self.timed.health_ammo.expect("health ammunition");
        self.health_ready = now + if overheated { ammo.overheat_heal_delay_ms } else { ammo.heal_delay_ms };
        self.health_updated = now;
    }

    pub fn health_recovery(&mut self, now: u64) -> f32 {
        let Some(ammo) = self.timed.health_ammo else { return 0. };
        let elapsed = now.saturating_sub(self.health_updated.max(self.health_ready));
        self.health_updated = now;
        elapsed as f32 * ammo.heal_per_second / 1000.
    }

    pub fn projectile(self) -> Option<content::ProjectileWeapon> { self.projectile }
    pub fn can_fire(self, now: u64, rpm_bonus: f32) -> bool {
        !self.expired(now) && self.projectile.is_none_or(|p|
            self.last_shot.is_none_or(|last| now.saturating_sub(last) as f32 >= p.interval_ms as f32 * 0.85 / (1. + rpm_bonus)))
    }
    pub fn ability_cooldown(self) -> Option<u64> { self.projectile.and_then(|p| p.cooldown_ms) }

    pub fn detection(self) -> Option<content::Detection> { self.timed.detection }
    pub fn remaining_ms(self, now: u64) -> u64 {
        self.started_at.map_or(self.timed.duration_ms, |start| self.timed.duration_ms.saturating_sub(now.saturating_sub(start)).max(1))
    }

    /// Sonar's vision graph is the equipment graph's first child.
    fn detection_instance(self) -> Id {
        super::first_child(self.instance)
    }

    pub fn pulse_created(self, actor: Id, pulse: i32, ids: &mut IdTable, build: &Build) -> Vec<u8> {
        let Some(detection) = self.timed.detection else { return Vec::new() };
        let instance = self.detection_instance();
        let mut frames = crate::game::events::announce(build, ids, &[instance]);
        frames.extend(super::pulse_created(build, actor, instance, detection.pulse_node, pulse, ids));
        frames
    }

    /// The detection sweep due now, if any.
    pub fn take_detection(&mut self, now: u64) -> Option<content::Detection> {
        let detection = self.timed.detection.filter(|_| now >= self.next_detection)?;
        self.next_detection = now + detection.interval_ms;
        Some(detection)
    }

    /// Publish each percentage change; input frequency cannot change the drain rate.
    pub fn update(&mut self, now: u64) -> Option<i32> {
        if let Some(projectile) = self.projectile {
            if projectile.cooldown_ms.is_some() { return None; }
            let charge = self.unspent_charge();
            if charge == self.last_charge { return None; }
            self.last_charge = charge;
            return Some(charge);
        }
        let started_at = self.started_at?;
        let duration = self.timed.duration_ms;
        let remaining = duration.saturating_sub(now.saturating_sub(started_at));
        let charge = ((remaining * 100 / duration) as i32) * (self.timed.charge / 100);
        if charge == self.last_charge { return None; }
        self.last_charge = charge;
        Some(charge)
    }

    /// Ends the equipment graph. The child graph ends itself: its destroy path (expiry, weapon
    /// change, death) plays the break effect, and stopping it there left a dome behind in S2.
    pub fn stop(self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        super::stop(build, actor, self.instance, ids)
    }

    /// Removes the same object that was spawned or confirmed for this use.
    pub fn remove_object(self, ids: &IdTable, build: &Build) -> Vec<u8> {
        self.object.map_or_else(Vec::new, |object| object_state::remove_skill_object(build, object, ids))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::content::items::{self, AEGIS};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{FrameReader, Message};

    fn frames(bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut reader = FrameReader::default();
        reader.push(bytes);
        std::iter::from_fn(|| reader.next_frame().unwrap()).collect()
    }

    fn opcodes(frames: &[Vec<u8>]) -> Vec<u16> {
        frames.iter().map(|frame| Message::parse(frame).unwrap().opcode).collect()
    }

    fn skill(started_at: u64) -> EquippedSkill {
        let id = |low| Id { low, high: LOCAL_PLAYER.high };
        EquippedSkill::accepted(Id::NULL, id(0x220), items::equipped_timed(), started_at, id(0x221))
    }

    #[test]
    fn a_captured_field_deployment_needs_the_granted_ultimate_and_keeps_its_area_where_it_began() {
        let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let item = Id { low: 0x10c, high: LOCAL_PLAYER.high };
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let (_, item_type, field) = Field::matches(&request, [(item, supremo), (Id::NULL, Id::NULL)]).unwrap();
        assert_eq!(item_type, supremo);
        assert!(Field::matches(&request, [(item, AEGIS), (Id::NULL, Id::NULL)]).is_none());
        request.flags = 0;
        assert!(Field::matches(&request, [(item, supremo), (Id::NULL, Id::NULL)]).is_none());
        let mut use_ = Field::accepted(item_type, field, item, [1., 2., 3.], 1000);
        assert!(use_.area_heal(1499).is_none(), "the activation animation does not heal yet");
        use_.deploy(1500);
        let (heal, remaining, at) = use_.area_heal(1500).unwrap();
        assert_eq!((heal.radius, remaining, at), (6., field.duration_ms, [1., 2., 3.]));
        assert!(use_.area_heal(1500 + field.duration_ms).is_none());
        let instance = Id { low: 0x201, high: LOCAL_PLAYER.high };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&use_.resources());
        ids.add(&[instance]);
        let frames = frames(&use_.start(LOCAL_PLAYER, instance, &ids, season3()));
        assert_eq!(opcodes(&frames), [season3().events.skill_start]);
    }

    #[test]
    fn drone_swarm_spike_takes_hostile_fire_until_its_authored_health_is_gone() {
        let swarm = Id::from_guid("2705146762B0FA620002BD559797469A").unwrap();
        let Some(Mechanic::DeployedField(field)) = content::get().ability(swarm).unwrap().mechanic else { panic!("Drone Swarm") };
        let FieldEffect::Damage { object: Some(kind), .. } = field.effect else { panic!("spike") };
        assert_eq!(kind.health, Some(500));
        let instance = Id { low: 0x201, high: LOCAL_PLAYER.high };
        let mut use_ = Field::accepted(swarm, field, instance, [1., 2., 3.], 1000);
        assert!(use_.damage_object(100.).is_none(), "no spike yet");
        let request = ObjectRequest { source: instance, node: kind.spawn_node, object: Id { low: 0x300, high: LOCAL_PLAYER.high },
            type_id: kind.type_id, bound: false, position: [0., 0.01, 0.], rotation: [0.; 3] };
        assert!(use_.accept_object(&request, LOCAL_PLAYER).is_some());
        assert_eq!(use_.damage_object(18.), Some(482.));
        assert_eq!(use_.damage_object(-5.), Some(482.), "negative damage heals nothing");
        assert_eq!(use_.damage_object(1000.), Some(0.));
        assert_eq!(use_.damage_object(18.), Some(0.), "health stays at zero");
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, request.object]);
        let health = Message::parse(&object_state::skill_object_health(season3(), request.object, 0., &ids)).unwrap();
        assert_eq!(health.opcode, season3().events.object_state);
    }

    #[test]
    fn a_captured_lockout_deployment_is_a_granted_field_whose_sweep_grows_after_its_animation() {
        let lockout = Id::from_guid("93D3086562A757CD0005BD94011DEAC6").unwrap();
        let frame = Message::parse(&fixture!("season3-lockout-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let item = Id { low: 0x10c, high: LOCAL_PLAYER.high };
        let (_, item_type, field) = Field::matches(&request, [(item, lockout), (Id::NULL, Id::NULL)]).unwrap();
        assert_eq!(item_type, lockout);
        assert!(Field::matches(&request, [(item, items::AEGIS), (Id::NULL, Id::NULL)]).is_none());
        request.flags = 0;
        assert!(Field::matches(&request, [(item, lockout), (Id::NULL, Id::NULL)]).is_none());
        let FieldEffect::Lockout { charge, lockout: sweep } = field.effect else { panic!("Lockout is a sweep") };
        assert_eq!((sweep.radius, sweep.status_ms, charge), (450., 20_000, 2000));
        let use_ = Field::accepted(item_type, field, item, [0.; 3], 10_000);
        assert!(use_.lockout(10_999).is_none(), "the animation plays first");
        assert_eq!(use_.lockout(11_000).unwrap().1, 0.);
        assert_eq!(use_.lockout(12_000).unwrap().1, 112.5);
        assert_eq!(use_.lockout(13_999).unwrap().1.round(), 337.);
        assert!(use_.lockout(14_000).is_none(), "the sweep ends with the graph");
    }

    #[test]
    fn captured_aegis_graph_requires_the_granted_ultimate_and_exact_resources() {
        let frame = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let item = Id { low: 0x10c, high: LOCAL_PLAYER.high };
        let granted = [(item, AEGIS), (Id::NULL, Id::NULL)];
        assert_eq!(EquippedSkill::matches(&request, granted), Some((item, items::equipped_timed())));
        assert!(EquippedSkill::matches(&request, [(item, Id::NULL), granted[1]]).is_none());
        request.scripts[1] = Id::NULL;
        assert!(EquippedSkill::matches(&request, granted).is_none());
        request.scripts[1] = items::equipped_timed().equip_script;
        request.flags = 1;
        assert!(EquippedSkill::matches(&request, granted).is_none());
        request.flags = 0;
        request.reused_instance = true;
        assert!(EquippedSkill::matches(&request, granted).is_none());
    }

    #[test]
    fn dome_starts_its_child_graph_without_duplicating_the_local_prediction() {
        let skill = skill(0);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, items::equipped_timed().equip_script, skill.instance]);
        ids.add(&skill.resources());
        for build in [season2(), season3()] {
            let frames = frames(&skill.spawn(LOCAL_PLAYER, &ids, build));
            assert_eq!(opcodes(&frames), [build.events.skill_start]);
            let equip = items::equipped_timed().equip_script;
            let start = StartRequest { actor: LOCAL_PLAYER, scripts: [items::equipped_timed().object.unwrap().script, equip, equip],
                instance: skill.child, arguments: Vec::new(), flags: 0, reused_instance: false };
            assert_eq!(frames[0], start.message(&ids, build));
        }
    }

    #[test]
    fn stop_and_removal_match_the_original_codecs() {
        let mut skill = skill(0);
        let object = Id { low: 0x222, high: LOCAL_PLAYER.high };
        skill.object = Some(object);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, skill.instance]);
        ids.add(&[object]);
        ids.add(&skill.resources());
        for (build, fixture) in [(season2(), fixture!("season2-skill-stop-unconditional")),
                                 (season3(), fixture!("season3-skill-stop-unconditional"))] {
            assert_eq!(skill.stop(LOCAL_PLAYER, &ids, build), fixture);
            assert_eq!(opcodes(&frames(&skill.remove_object(&ids, build))), [build.events.object_removal]);
        }
    }

    #[test]
    fn a_local_prediction_becomes_the_only_object_that_expiry_removes() {
        for build in [season2(), season3()] {
            let mut skill = skill(0);
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER, items::equipped_timed().equip_script, skill.instance]);
            ids.add(&skill.resources());
            assert_eq!(opcodes(&frames(&skill.spawn(LOCAL_PLAYER, &ids, build))), [build.events.skill_start]);
            assert!(skill.remove_object(&ids, build).is_empty());
            let mut request = ObjectRequest::parse(season2(), &fixture!("season2-aegis-object-request-raw"), LOCAL_PLAYER).unwrap();
            request.source = skill.child;
            let count = ids.next_index();
            for bad in [ObjectRequest { source: Id::NULL, ..request }, ObjectRequest { node: 576, ..request },
                        ObjectRequest { type_id: 1, ..request }, ObjectRequest { object: skill.instance, ..request }] {
                let before = skill;
                assert!(skill.on_object(&bad, LOCAL_PLAYER, &mut ids, build).is_err());
                assert_eq!(skill, before);
                assert_eq!(ids.next_index(), count);
            }
            let reply = skill.on_object(&request, LOCAL_PLAYER, &mut ids, build).unwrap().unwrap();
            assert_eq!(opcodes(&frames(&reply)), [build.events.id_table, build.events.object_state]);
            assert_eq!(ids.next_index(), count + 1);
            assert!(skill.on_object(&request, LOCAL_PLAYER, &mut ids, build).unwrap().is_none());
            let expected = object_state::remove_skill_object(build, request.object, &ids);
            assert_eq!(skill.remove_object(&ids, build), expected);
            let other = ObjectRequest { object: Id { low: request.object.low + 1, ..request.object }, ..request };
            assert!(skill.on_object(&other, LOCAL_PLAYER, &mut ids, build).is_err());
            assert_eq!(ids.next_index(), count + 1, "a second request cannot reserve another object ID");
        }
    }

    #[test]
    fn charge_drains_over_fifteen_seconds_independently_of_input_rate() {
        let mut skill = skill(1000);
        assert_eq!(skill.update(1000), None);
        assert_eq!(skill.update(8500), Some(1000));
        assert_eq!(skill.update(8501), Some(980));
        assert_eq!(skill.update(8510), None);
        assert!(!skill.expired(15_999));
        assert!(skill.expired(16_000));
        assert_eq!(skill.update(16_000), Some(0));
    }

    #[test]
    fn health_ammo_recovery_waits_for_idle_and_overheat() {
        let item = Id::from_guid("E514ACF964F68BC10005E3CDB7AB8853").unwrap();
        let Some(Mechanic::EquippedTimed(timed)) = content::get().ability(item).unwrap().mechanic else { panic!("Killstar mechanic") };
        let mut skill = EquippedSkill::accepted(item, LOCAL_PLAYER, timed, 1000, Id::NULL);
        assert_eq!(skill.health_recovery(1700), 0.);
        assert_eq!(skill.health_recovery(2000), 9.);
        skill.spend_health(2100, false);
        assert_eq!(skill.health_recovery(2800), 0.);
        assert_eq!(skill.health_recovery(3000), 4.5);
        skill.spend_health(3100, true);
        assert_eq!(skill.health_recovery(5500), 0.);
        assert_eq!(skill.health_recovery(5700), 4.5);
        assert_eq!(skill.health_recovery(5800), 4.5);
    }

    #[test]
    fn killstar_keeps_its_duration_until_the_first_accepted_round() {
        let item = Id::from_guid("E514ACF964F68BC10005E3CDB7AB8853").unwrap();
        let Some(Mechanic::EquippedTimed(timed)) = content::get().ability(item).unwrap().mechanic else { panic!("Killstar") };
        let mut skill = EquippedSkill::accepted(item, LOCAL_PLAYER, timed, 1000, Id::NULL);
        assert_eq!(skill.update(50_000), None);
        assert!(!skill.expired(50_000));
        skill.fired(50_000);
        assert_eq!(skill.update(65_000), Some(500));
        assert!(!skill.expired(69_999));
        assert!(skill.expired(70_000));
        // Each burst answers FiredWeapon's wait once, then FiredWeaponEnded's once the rounds stop.
        let mut burst = EquippedSkill::accepted(item, LOCAL_PLAYER, timed, 1000, Id::NULL);
        assert_eq!(burst.fire_wait(2000), None, "no round yet");
        burst.fired(2000);
        assert_eq!(burst.fire_wait(2010), Some(32015));
        burst.fired(2060);
        assert_eq!(burst.fire_wait(2100), None);
        assert_eq!(burst.fire_wait(2310), None, "a short gap between input batches is still the burst");
        assert_eq!(burst.fire_wait(2311), Some(32016));
        assert_eq!(burst.fire_wait(9000), None);
        burst.fired(9000);
        assert_eq!(burst.fire_wait(9001), Some(32015), "the next burst waits again");
        // LastBulletOfAClip asks for Ultra009_Lockout; the server applies it, and its graph overheats the weapon.
        let ammo = timed.health_ammo.unwrap();
        let lockout = ammo.overheat.unwrap();
        assert_eq!((lockout.status_action, lockout.status_script, lockout.blocks_fire, ammo.overheat_ms),
            (Id::from_guid("DC599D7566879C5A0002DB40DECAB223").unwrap(), Some(Id::from_guid("DC599D7566879E3300032175C7EC25ED").unwrap()), true, 2500));
    }

    #[test]
    fn first_shot_duration_waits_for_ignition_then_runs_through_interruptions() {
        let timed = EquippedTimed { starts_on_fire: true, duration_ms: 12_000, ..items::equipped_timed() };
        let mut skill = EquippedSkill::accepted(Id::NULL, LOCAL_PLAYER, timed, 1000, Id::NULL);
        assert_eq!(skill.update(100_000), None);
        assert!(!skill.expired(100_000), "drawing alone spends no fuel");
        skill.fired(100_000);
        assert_eq!(skill.update(106_000), Some(1000));
        skill.fired(110_000);
        assert!(!skill.expired(111_999));
        assert!(skill.expired(112_000), "a later shot cannot restart the timer");
        assert_eq!(skill.update(112_000), Some(0));
    }

    fn sonar(instance: Id) -> EquippedSkill {
        let item = Id::from_guid("5C421F5C6009992D0002D57F52953835").unwrap();
        let Some(Mechanic::EquippedTimed(timed)) = content::get().ability(item).unwrap().mechanic else { panic!("Sonar mechanic") };
        EquippedSkill::accepted(item, instance, timed, 0, Id::NULL)
    }

    #[test]
    fn sonar_replies_address_the_native_first_child_for_owner_and_observer() {
        // Captured parent/vision IDs; the counter wraps within the third dword.
        for (parent, child) in [
            (Id { low: 0xaacc_2eb4_6aec_e7bd, high: 0x0001_0943_83ed_6b18 },
             Id { low: 0xaacc_2eb4_6aec_e7bd, high: 0x0001_0943_88bd_d561 }),
            (Id { low: 0x0003_0000_0000_0018, high: 0x0000_0001_0000_0000 },
             Id { low: 0x0003_0000_0000_0018, high: 0x0000_0001_0000_0001 }),
        ] {
            let skill = sonar(parent);
            assert_eq!(skill.detection_instance(), child);
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER, parent]);
            let reply = frames(&skill.pulse_created(LOCAL_PLAYER, 7, &mut ids, season3()));
            assert_eq!(opcodes(&reply), [season3().events.id_table, season3().events.pulse_creation.unwrap()]);
            let message = Message::parse(reply.last().unwrap()).unwrap();
            let mut reader = crate::wire::Reader::new(&message.body);
            assert_eq!(reader.int().unwrap(), 1);
            assert_eq!(reader.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
            assert_eq!(reader.uint().unwrap(), ids.index(child).unwrap());
            assert_eq!(reader.int().unwrap(), 42959);
            assert!(!reader.boolean().unwrap());
            assert_eq!(reader.int().unwrap(), 7);
            reader.finish().unwrap();
        }
    }

    #[test]
    fn sonar_pulses_continue_past_half_charge_until_the_ten_second_deadline() {
        let mut skill = sonar(Id { low: 0x115, high: LOCAL_PLAYER.high });
        assert!(skill.take_detection(0).is_none());
        for now in (500..10_000).step_by(500) {
            assert!(!skill.expired(now));
            assert_eq!(skill.take_detection(now).unwrap().pulse_node, 42959);
            assert!(skill.take_detection(now).is_none());
        }
        assert_eq!(skill.update(5000), Some(1000));
        assert!(!skill.expired(9999));
        assert!(skill.expired(10_000));
        assert_eq!(skill.update(10_000), Some(0));
    }
}
