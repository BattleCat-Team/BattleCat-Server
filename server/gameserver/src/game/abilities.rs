//! Ability uses, object lifetimes and refills; mechanics come from data/content.

use crate::build::Build;
use crate::content::{self, Ammo, Mechanic};
use crate::game::actions::{SkillCooldownAction, ThrowRequest};
use crate::game::events;
use crate::game::inventory::{self, Inventory};
use crate::game::remote_player::Shown;
use crate::game::skills::{self, Deployment, EquippedSkill, Field, Grenade, ObjectRequest, StartRequest, UserStatus};
use crate::game::world::LOCAL_PLAYER;
use crate::wire::{Id, IdTable};

const MAX_ACTIVE_GRENADES: usize = 16;
/// After a timed ultimate ends, its object waits at most this long for the client's weapon change.
const OBJECT_REMOVAL_DELAY_MS: u64 = 1000;
/// The impact graph must exist on the client before its node can receive a pulse.
const FIRST_PULSE_DELAY_MS: u64 = 500;
/// A pulsing graph starts its own cooldown when its duration ends; a stop any earlier prevents that.
const PULSE_GRAPH_GRACE_MS: u64 = 1000;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ActiveGrenade {
    pub grenade: Grenade,
    request: ThrowRequest,
    clock: u64,
    impact: Option<Id>,
    object: Option<crate::game::object_state::WorldSkillObject>,
    /// When the next sonar pulse is created.
    next_pulse: u64,
}

/// How long after a use the server makes an ability, ultimate or gadget available again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refill {
    pub ability_ms: u64,
    pub ultimate_ms: u64,
    pub gadget_ms: u64,
}

/// An ultimate's charge, restored once its Practice delay has passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UltraRefill {
    pub(super) item: Id,
    charge: i32,
    pub(super) at: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct HealingArea {
    pub instance: Id,
    pub heal: content::AreaHeal,
    pub remaining_ms: u64,
    /// None for an area that follows its living user.
    pub position: Option<[f32; 3]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Abilities {
    refill: Option<Refill>,
    ultimate_spent: bool,
    pulses: i32,
    /// Sequence of the newest processed owned throw, including attempts during cooldown.
    pub(super) thrown: Option<u32>,
    pub(super) grenades: Vec<ActiveGrenade>,
    pub(super) deployment: Option<Deployment>,
    pub(super) equipped: Option<EquippedSkill>,
    pub(super) field: Option<Field>,
    pub(super) status: Option<UserStatus>,
    /// An ended ultimate whose skill object goes with the client's next weapon change.
    pub(super) object_removal: Option<(EquippedSkill, u64)>,
    pub(super) ultra_refill: Option<UltraRefill>,
    /// The deployed ability's item instance and the time it is refilled.
    pub(super) deployment_refill: Option<(Id, u64)>,
    pub(super) gadget_refill_at: Option<u64>,
    /// What other players have yet to see of these uses.
    shown: Vec<Shown>,
}

impl Abilities {
    pub fn new(refill: Option<Refill>) -> Self {
        Self { refill, ultimate_spent: false, pulses: 0, thrown: None, grenades: Vec::new(), deployment: None, equipped: None, field: None, status: None, object_removal: None,
            ultra_refill: None, deployment_refill: None, gadget_refill_at: None, shown: Vec::new() }
    }

    #[cfg(test)]
    pub fn start_impact(&mut self, grenade: Grenade) {
        let request = crate::game::input::decode(crate::build::season3(), &crate::wire::Message::parse(&fixture!("season3-biovida-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        self.grenades.push(ActiveGrenade { grenade, request, clock: 0, impact: Some(LOCAL_PLAYER), object: None, next_pulse: 0 });
    }

    /// Active healing areas, including simultaneous ability and ultimate uses.
    pub fn healing_areas(&self, now: u64) -> Vec<HealingArea> {
        let mut areas = Vec::new();
        if let Some(field) = self.field && let Some((heal, remaining, at)) = field.area_heal(now) {
            areas.push(HealingArea { instance: field.instance, heal, remaining_ms: remaining, position: Some(at) });
        }
        if let Some(deployment) = self.deployment && let Some((heal, remaining, at)) = deployment.area_heal(now) {
            areas.push(HealingArea { instance: deployment.instance, heal, remaining_ms: remaining, position: Some(at) });
        }
        for active in &self.grenades {
            if let (Some(instance), Some(heal)) = (active.impact, active.grenade.area_heal)
                && now < active.grenade.explode_at {
                areas.push(HealingArea { instance, heal, remaining_ms: active.grenade.explode_at - now, position: None });
            }
        }
        areas
    }

    /// The body part that names the shield this player holds, if any.
    pub fn shield_part(&self) -> Option<Id> {
        self.field.and_then(Field::shield_part)
    }

    pub fn take_shown(&mut self) -> Vec<Shown> {
        std::mem::take(&mut self.shown)
    }

    pub fn damage_deployment(&mut self, damage: f32, now: u64) {
        let deployment = self.deployment.as_mut().expect("validated deployment hit");
        deployment.damage(damage, now);
        let delay = deployment.refill_delay(self.refill);
        self.deployment_refill = self.deployment_refill.map(|(item, _)| (item, deployment.refill_at(delay)));
        self.shown.push(Shown::DeploymentHealth(*deployment));
    }

    /// What a player who starts seeing this one needs of the uses still running.
    pub fn ongoing(&self, now: u64) -> Vec<Shown> {
        let mut shown = Vec::new();
        for active in self.grenades.iter().filter(|active| now < active.grenade.explode_at) {
            shown.push(match active.impact {
                None => Shown::Thrown { request: active.request.clone(), clock: active.clock },
                Some(instance) => Shown::Grenade { grenade: active.grenade, instance, server_clock: now },
            });
            if let Some(object) = active.object { shown.push(Shown::GrenadeObject(object)); }
        }
        if let Some(skill) = self.equipped {
            shown.push(Shown::SkillStarted { request: skill.start_request(LOCAL_PLAYER), skill });
            if skill.object().is_some() {
                shown.push(Shown::SkillObject(skill));
            }
        }
        if let Some(deployment) = self.deployment.filter(|deployment| deployment.created().is_some()) {
            shown.push(Shown::Deployment(deployment));
        }
        if let Some(field) = self.field { shown.push(Shown::Field(field)); }
        if let Some(status) = self.status {
            shown.push(Shown::Status(UserStatus { remaining_ms: status.until.saturating_sub(now), ..status }));
        }
        shown
    }

    /// Tracks a supported, owned equipment graph. Its prediction already runs in the client.
    pub fn on_skill_start(&mut self, build: &Build, inventory: &mut Inventory, request: &StartRequest, ids: &mut IdTable,
        now: u64, position: [f32; 3]) -> Option<Vec<u8>> {
        if request.instance.high == LOCAL_PLAYER.high || ids.index(request.instance).is_some() {
            return None;
        }
        let skills = inventory.skill_items()?;
        if !build.ability_mechanics.contains(&skills[0].1) { return None; }
        if let Some((item, item_type, deployed)) = Field::matches(request, skills) {
            let field = Field::accepted(item_type, deployed, request.instance, position, now);
            let mut frames = events::announce(build, ids, &field.resources());
            frames.extend(events::announce(build, ids, &[request.instance]));
            let ability = deployed.cooldown_ms.is_some();
            let busy = self.field.is_some() || if ability { self.deployment_refill.is_some() }
                else { self.ultimate_spent || self.ultra_refill.is_some_and(|refill| now < refill.at) };
            if busy {
                frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
                return Some(frames);
            }
            // The original receiver acknowledges this predicted instance without starting it again.
            frames.extend(field.start(LOCAL_PLAYER, request.instance, ids, build));
            self.shown.push(Shown::Field(field));
            self.field = Some(field);
            if ability {
                frames.extend(field.shield_raised(LOCAL_PLAYER, ids, build));
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 0, reserve: 0 })], ids));
            } else {
                self.ultra_refill = None;
                self.ultimate_spent = self.refill.is_none();
            }
            return Some(frames);
        }
        // The client starts this graph before its throw; a use during cooldown would wait for an
        // impact graph that never comes.
        if self.deployment_refill.is_some() && let Some((_, Mechanic::ThrownScript(thrown))) = granted_item(build, inventory)
            && request.scripts[0] == thrown.equip_script {
            let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
            frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
            return Some(frames);
        }
        let (item, timed) = EquippedSkill::matches(request, skills)?;
        let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
        if self.ultimate_spent || self.equipped.is_some() || self.ultra_refill.is_some_and(|refill| now < refill.at) {
            // A rejected prediction must end too, otherwise its HUD stays active locally.
            frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
            return Some(frames);
        }
        if self.ultra_refill.take().is_some() {
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, timed.charge, ids));
        }
        frames.extend(self.remove_object(build, ids));
        // The original receiver acknowledges this predicted instance without starting it again.
        frames.extend(request.message(ids, build));
        let child = inventory.instance();
        let skill = EquippedSkill::accepted(item, request.instance, timed, now, child);
        frames.extend(inventory.refill_signature(build, LOCAL_PLAYER, ids));
        frames.extend(events::announce(build, ids, &skill.resources()));
        frames.extend(skill.spawn(LOCAL_PLAYER, ids, build));
        self.shown.push(Shown::SkillStarted { request: request.clone(), skill });
        self.equipped = Some(skill);
        self.ultimate_spent = self.refill.is_none();
        Some(frames)
    }

    pub fn on_object(&mut self, build: &Build, request: &ObjectRequest, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        use anyhow::Context;
        if let Some(active) = self.grenades.iter_mut().find(|active| active.impact == Some(request.source)) {
            let kind = active.grenade.object_kind.context("the active impact graph has no skill object")?;
            anyhow::ensure!(!request.bound && request.node == kind.spawn_node && request.type_id == kind.type_id,
                "skill object does not match the active grenade");
            if active.object.is_some_and(|object| object.object == request.object) { return Ok(None); }
            anyhow::ensure!(active.object.is_none() && ids.index(request.object).is_none(), "grenade object ID is already in use");
            let object = active.grenade.world_object(request.object, request.source);
            let mut frames = events::announce(build, ids, &[object.object]);
            frames.extend(object.message(build, ids));
            active.object = Some(object);
            self.shown.push(Shown::GrenadeObject(object));
            return Ok(Some(frames));
        }
        let skill = self.equipped.as_mut().context("no active ultimate for the skill object")?;
        let frames = skill.on_object(request, LOCAL_PLAYER, ids, build)?;
        if frames.is_some() {
            let skill = *skill;
            self.shown.push(Shown::SkillObject(skill));
        }
        Ok(frames)
    }

    pub fn stop_ultimate(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let skill = self.equipped.take();
        let refill = self.ultra_refill.take();
        let mut frames = self.remove_object(build, ids);
        if let Some(field) = self.field.take() {
            frames.extend(field.stop(LOCAL_PLAYER, ids, build));
            if field.charge().is_some() { frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids)); }
            self.shown.push(Shown::FieldStopped { instance: field.instance });
        }
        if let Some(skill) = skill {
            frames.extend(self.remove_skill_object(skill, build, ids));
            frames.extend(self.stop_skill(skill, build, ids));
        }
        if let Some(charge) = skill.map(EquippedSkill::charge).or(refill.map(|refill| refill.charge)) {
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, charge, ids));
        }
        frames
    }

    /// Ends the status on its user, as its graph does for a shot, melee, damage or a cancellation.
    pub fn end_status(&mut self, build: &Build, ids: &IdTable, now: u64) -> Vec<u8> {
        let Some(status) = self.status.take() else { return Vec::new() };
        self.shown.push(Shown::StatusEnded { rule: status.rule });
        self.deployment_refill = Some((status.item, now + status.refill_ms));
        for active in self.grenades.iter_mut().filter(|active| active.grenade.self_status.is_some()) {
            active.grenade.explode_at = active.grenade.explode_at.min(now);
        }
        status.end(build, LOCAL_PLAYER, ids)
    }

    /// The client ends a held ability itself and reports its cooldown when it does.
    pub fn on_cooldowns(&mut self, build: &Build, inventory: &mut Inventory, cooldowns: &[SkillCooldownAction], ids: &mut IdTable, now: u64) -> Vec<u8> {
        let mut frames = Vec::new();
        if let Some(field) = self.field.filter(|field| field.cooldown_ms().is_some()
            && cooldowns.iter().any(|cooldown| cooldown.script == field.equip_script())) {
            frames.extend(self.finish_ability_field(field, build, inventory, ids, now));
        }
        let unreported = cooldowns.iter().find(|cooldown| cooldown.seconds == 0.);
        if let (Some(cooldown), Some((_, at))) = (unreported, self.deployment_refill)
            && let Some((_, Mechanic::ThrownScript(thrown))) = granted_item(build, inventory)
            && cooldown.script == thrown.equip_script && at > now {
            frames.extend(events::announce(build, ids, &[cooldown.script]));
            let sequence = inventory.sequence();
            frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, sequence, cooldown.script, (at - now) as f32 / 1000., ids).unwrap_or_default());
        }
        frames
    }

    fn finish_ability_field(&mut self, field: Field, build: &Build, inventory: &Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        self.field = None;
        self.shown.push(Shown::FieldStopped { instance: field.instance });
        if let Some(cooldown) = field.cooldown_ms() && let Some((item, _)) = inventory.ability() {
            self.deployment_refill = Some((item, now + self.refill.map_or(cooldown, |refill| refill.ability_ms)));
        }
        field.stop(LOCAL_PLAYER, ids, build)
    }

    pub fn end_skill_uses(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames = self.stop_ultimate(build, ids);
        frames.extend(self.end_status(build, ids, 0));
        for active in self.grenades.iter_mut().filter(|active| active.grenade.pulse.is_some()) {
            active.grenade.explode_at = 0;
        }
        if let Some(deployment) = self.deployment.take() {
            frames.extend(deployment.remove(build, ids));
            self.shown.push(Shown::DeploymentRemoved(deployment));
        }
        self.deployment_refill = None;
        self.ultimate_spent = false;
        frames
    }

    /// Admin: fills the ultimate meter, as matches do not build charge yet.
    pub fn admin_charge(&mut self, build: &Build, charge: i32, ids: &IdTable) -> Vec<u8> {
        self.ultimate_spent = false;
        self.ultra_refill = None;
        events::ultimate_snapshot(build, LOCAL_PLAYER, charge, ids)
    }

    pub fn end_gadget_refill(&mut self) {
        self.gadget_refill_at = None;
    }

    /// The client plays the dome's break effect on its weapon change. After a weapon change the
    /// object goes at once; after expiry it waits for the client's automatic weapon change.
    pub(super) fn finish_ultimate(&mut self, build: &Build, ids: &IdTable, now: u64, weapon_changed: bool) -> Vec<u8> {
        let skill = self.equipped.take().expect("active ultimate");
        self.ultra_refill = self.refill.map(|refill| UltraRefill { item: skill.item, charge: skill.charge(), at: now + refill.ultimate_ms });
        let mut frames = Vec::new();
        if weapon_changed {
            frames.extend(self.remove_skill_object(skill, build, ids));
        } else {
            self.object_removal = Some((skill, now + OBJECT_REMOVAL_DELAY_MS));
        }
        frames.extend(self.stop_skill(skill, build, ids));
        frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
        frames
    }

    fn remove_object(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some((skill, _)) = self.object_removal.take() else { return Vec::new() };
        self.remove_skill_object(skill, build, ids)
    }

    fn remove_skill_object(&mut self, skill: EquippedSkill, build: &Build, ids: &IdTable) -> Vec<u8> {
        if skill.object().is_some() {
            self.shown.push(Shown::SkillObjectRemoved(skill));
        }
        skill.remove_object(ids, build)
    }

    fn stop_skill(&mut self, skill: EquippedSkill, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.shown.push(Shown::SkillStopped(skill));
        skill.stop(LOCAL_PLAYER, ids, build)
    }

    /// Advances timed uses and refills; runs before the batch's own actions.
    pub fn tick(&mut self, build: &Build, inventory: &mut Inventory, ids: &mut IdTable, server_clock: u64, clock: u64) -> Vec<u8> {
        let mut frames = Vec::new();
        if self.object_removal.is_some_and(|(_, at)| server_clock >= at) {
            frames.extend(self.remove_object(build, ids));
        }
        if let Some(field) = self.field.filter(|field| field.expired(server_clock)) {
            frames.extend(self.finish_ability_field(field, build, inventory, ids, server_clock));
            if let Some(charge) = field.charge() {
                if let Some(refill) = self.refill {
                    let item = inventory.skill_items().map_or(Id::NULL, |skills| skills[0].0);
                    self.ultra_refill = Some(UltraRefill { item, charge, at: server_clock + refill.ultimate_ms });
                }
                frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
            }
        }
        if self.status.is_some_and(|status| server_clock >= status.until) {
            frames.extend(self.end_status(build, ids, server_clock));
        } else if let Some(status) = self.status.as_mut().filter(|status| status.graph.is_none()) {
            frames.extend(status.start_graph(build, LOCAL_PLAYER, inventory.instance(), ids));
        }
        if self.equipped.is_some_and(|skill| skill.expired(server_clock)) {
            frames.extend(self.finish_ultimate(build, ids, server_clock, false));
        } else if let Some(skill) = &mut self.equipped {
            if let Some(detection) = skill.take_detection(server_clock) {
                self.pulses += 1;
                frames.extend(skill.pulse_created(LOCAL_PLAYER, self.pulses, ids, build));
                self.shown.push(Shown::Detected { group: skill.instance, detection, duration_ms: skill.duration_ms(), pulse: self.pulses });
            }
            if let Some(charge) = skill.update(server_clock) {
                frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, charge, ids));
            }
        }
        if let Some(refill) = self.ultra_refill.filter(|refill| server_clock >= refill.at) {
            if inventory.skill_items().is_some_and(|skills| skills[0].0 == refill.item) {
                frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, refill.charge, ids));
            }
            self.ultra_refill = None;
        }
        if let Some(deployment) = &mut self.deployment {
            if deployment.expired(server_clock) {
                frames.extend(deployment.remove(build, ids));
                self.shown.push(Shown::DeploymentRemoved(*deployment));
                self.deployment = None;
            } else {
                let entered = deployment.update(LOCAL_PLAYER, server_clock, clock as i64, build, ids);
                if !entered.is_empty() {
                    self.shown.push(Shown::Deployment(*deployment));
                }
                frames.extend(entered);
            }
        }
        if let Some((item, _)) = self.deployment_refill.filter(|&(_, at)| server_clock >= at) {
            if inventory.ability().is_some_and(|(instance, _)| instance == item) {
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 1, reserve: 0 })], ids));
            }
            self.deployment_refill = None;
        }
        self.grenades.retain_mut(|active| {
            let grenade = &active.grenade;
            if let Some(instance) = active.impact {
                if server_clock < grenade.explode_at {
                    if let Some(pulse) = grenade.pulse.filter(|_| server_clock >= active.next_pulse) {
                        active.next_pulse += pulse.interval_ms;
                        self.pulses += 1;
                        frames.extend(skills::pulse_created(build, LOCAL_PLAYER, instance, pulse.node, self.pulses, ids));
                        self.shown.push(Shown::Pulse { instance, kind: pulse, pulse: self.pulses });
                    }
                    return true;
                }
                if grenade.pulse.is_some() {
                    if server_clock < grenade.explode_at + PULSE_GRAPH_GRACE_MS { return true; }
                    frames.extend(skills::stop(build, LOCAL_PLAYER, instance, ids));
                }
                if let Some(object) = active.object {
                    frames.extend(crate::game::object_state::remove_skill_object(build, object.object, ids));
                }
                self.shown.push(Shown::GrenadeRemoved { instance });
                return false;
            }
            if server_clock < grenade.handover_at { return true; }
            let instance = inventory.instance();
            frames.extend(events::announce(build, ids, &[grenade.script, grenade.equip, instance]));
            frames.extend(grenade.message(LOCAL_PLAYER, instance, server_clock, ids, build));
            self.shown.push(Shown::Grenade { grenade: *grenade, instance, server_clock });
            active.impact = Some(instance);
            active.next_pulse = server_clock + FIRST_PULSE_DELAY_MS;
            if let (Some(kind), Some((item, _))) = (grenade.self_status, self.deployment_refill) {
                let remaining_ms = grenade.explode_at.saturating_sub(server_clock);
                let refill_ms = self.refill.map_or(grenade.cooldown_ms, |refill| refill.ability_ms);
                let status = UserStatus { kind, rule: inventory.instance(), item, refill_ms, graph: None, remaining_ms, until: grenade.explode_at };
                frames.extend(status.activate(build, LOCAL_PLAYER, ids));
                self.shown.push(Shown::Status(status));
                self.status = Some(status);
            }
            if server_clock >= grenade.explode_at { self.shown.push(Shown::GrenadeRemoved { instance }); }
            server_clock < grenade.explode_at
        });
        if self.gadget_refill_at.is_some_and(|at| server_clock >= at) {
            frames.extend(inventory.replenish_gadget(build, LOCAL_PLAYER, ids));
            self.gadget_refill_at = None;
        }
        frames
    }

    pub fn on_equip(&mut self, build: &Build, item: Id, ids: &IdTable, now: u64) -> Vec<u8> {
        let mut frames = self.remove_object(build, ids);
        if self.equipped.is_some_and(|skill| item != skill.item) {
            frames.extend(self.finish_ultimate(build, ids, now, true));
        }
        frames
    }

    /// Accepts each new throw of an owned deployable ability or grenade and confirms it.
    pub fn on_throws(&mut self, build: &Build, inventory: &mut Inventory, throws: &[ThrowRequest], ids: &mut IdTable,
        server_clock: u64, clock: u64) -> Vec<u8> {
        let mut frames = Vec::new();
        let mut throws: Vec<_> = throws.iter().collect();
        throws.sort_by_key(|request| request.echo.sequence);
        for request in throws {
            if self.thrown.is_some_and(|newest| request.echo.sequence <= newest)
                || request.object_ids.iter().any(|&id| id != Id::NULL && ids.index(id).is_some()) {
                continue;
            }
            let ability = granted_ability(build, inventory, request);
            if let Some((weapon, Mechanic::DeployedNpc(npc))) = ability {
                if !Deployment::matches(request, &npc) { continue; }
                self.thrown = Some(request.echo.sequence);
                if self.deployment_refill.is_some() { continue; }
                let instance = inventory.instance();
                let entity = inventory.instance();
                let mut wanted = Deployment::resources(&npc).to_vec();
                wanted.extend([instance, entity]);
                frames.extend(events::announce(build, ids, &wanted));
                let deployment = Deployment::accepted(request, npc, weapon, clock as i64, server_clock, instance, entity);
                self.deployment_refill = Some((request.item, deployment.refill_at(deployment.refill_delay(self.refill))));
                self.deployment = Some(deployment);
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
            } else if let Some((weapon, Mechanic::ThrownScript(thrown))) = ability {
                if !Grenade::matches_ability(request, &thrown) { continue; }
                self.thrown = Some(request.echo.sequence);
                if self.deployment_refill.is_some() {
                    frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
                    continue;
                }
                let grenade = Grenade::ability(request, thrown, weapon, clock as i64, server_clock);
                let delay = self.refill.map_or(thrown.cooldown_ms, |refill| refill.ability_ms);
                self.deployment_refill = Some((request.item, grenade.explode_at + delay));
                self.grenades.push(ActiveGrenade { grenade, request: request.clone(), clock, impact: None, object: None, next_pulse: 0 });
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
            } else if self.grenades.len() < MAX_ACTIVE_GRENADES
                && let Some((weapon, grenade)) = inventory.consume_throw(request)
            {
                self.grenades.push(ActiveGrenade { grenade: Grenade::accepted(request, grenade, weapon, clock as i64, server_clock),
                    request: request.clone(), clock, impact: None, object: None, next_pulse: 0 });
                self.gadget_refill_at = self.refill.map(|refill| server_clock + refill.gadget_ms);
            } else {
                continue;
            }
            frames.extend(events::announce(build, ids, &request.echo.ids()));
            frames.extend(request.confirmation(ids, build, clock));
            self.shown.push(Shown::Thrown { request: request.clone(), clock });
            self.thrown = Some(request.echo.sequence);
        }
        frames
    }
}

/// The granted ability's item type and mechanic, when its build has verified them.
fn granted_item(build: &Build, inventory: &Inventory) -> Option<(Id, Mechanic)> {
    let (_, item_type) = inventory.ability()?;
    if !build.ability_mechanics.contains(&item_type) { return None; }
    Some((item_type, content::get().ability(item_type)?.mechanic?))
}

/// The granted ability's item type and mechanic, when this throw uses it.
fn granted_ability(build: &Build, inventory: &Inventory, request: &ThrowRequest) -> Option<(Id, Mechanic)> {
    inventory.ability().filter(|&(instance, _)| instance == request.item)?;
    granted_item(build, inventory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::gameplay::Gameplay, wire::{FrameReader, Message}};

    fn opcodes(bytes: &[u8]) -> Vec<u16> {
        let mut reader = FrameReader::default(); reader.push(bytes);
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode).collect()
    }

    #[test]
    fn a_deployed_field_stays_spent_in_a_match_after_it_ends() {
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(Mechanic::DeployedField(deployed)) = content::get().ability(supremo).unwrap().mechanic else { panic!("Medico Supremo mechanic") };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut abilities = Abilities::new(None);
        abilities.field = Some(Field::accepted(supremo, deployed, LOCAL_PLAYER, [0.; 3], 0));
        abilities.ultimate_spent = true;
        abilities.tick(season3(), &mut Inventory::default(), &mut ids, deployed.duration_ms - 1, 0);
        assert!(abilities.ultimate_spent, "it stays spent while it runs");
        abilities.tick(season3(), &mut Inventory::default(), &mut ids, deployed.duration_ms, 0);
        assert!(abilities.ultimate_spent && abilities.field.is_none());
    }

    #[test]
    fn field_reuse_requires_the_game_modes_refill_and_a_fresh_prediction() {
        let build = season3();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        for refill in [None, Some(Refill { ability_ms: 225, ultimate_ms: 1000, gadget_ms: 5000 })] {
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let mut inventory = Inventory::default();
            inventory.grant_skills(build, LOCAL_PLAYER, content::items::BIOVIDA_BOOST, supremo, &mut ids);
            let mut abilities = Abilities::new(refill);
            let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
            let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
            assert!(opcodes(&abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).unwrap())
                .contains(&build.events.skill_start));
            let ended = abilities.tick(build, &mut inventory, &mut ids, 10_000, 10_000);
            assert!(opcodes(&ended).contains(&build.events.skill_stop));
            request.instance.low += 1;
            let rejected = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 10_001, [0.; 3]).unwrap();
            assert!(opcodes(&rejected).contains(&build.events.skill_stop));
            assert!(abilities.field.is_none());
            abilities.tick(build, &mut inventory, &mut ids, 11_000, 11_000);
            request.instance.low += 1;
            let response = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 11_001, [0.; 3]).unwrap();
            assert_eq!(opcodes(&response).contains(&build.events.skill_start), refill.is_some());
            let stopped = abilities.end_skill_uses(build, &ids);
            if refill.is_some() {
                assert!(opcodes(&stopped).contains(&build.events.skill_stop));
                assert!(abilities.take_shown().iter().any(|shown| matches!(shown, Shown::FieldStopped { .. })));
            }
            assert!(abilities.field.is_none());
        }
    }

    #[test]
    fn an_unverified_build_does_not_start_the_shared_libertad_mechanics() {
        let build = season2();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let remedio = Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap();
        for ability in [content::items::BIOVIDA_BOOST, remedio] {
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let mut inventory = Inventory::default();
            inventory.grant_skills(build, LOCAL_PLAYER, ability, supremo, &mut ids);
            let mut abilities = Abilities::new(None);
            let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
            let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
            assert!(abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).is_none());
            let frame = Message::parse(&fixture!("season3-biovida-throw-input")).unwrap();
            let mut thrown = crate::game::input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
            thrown.item = inventory.ability().unwrap().0;
            assert!(abilities.on_throws(build, &mut inventory, &[thrown], &mut ids, 0, 0).is_empty());
            assert!(abilities.field.is_none() && abilities.deployment.is_none() && abilities.grenades.is_empty());
        }
    }

    #[test]
    fn a_ground_frag_does_not_hide_biovida_or_the_ultimate_healing_area() {
        use crate::content::items;
        let mut abilities = Abilities::new(None);
        let mut frag = crate::game::input::decode(season3(), &Message::parse(&fixture!("season3-frag-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        frag.fuse_ms = 3500;
        abilities.start_impact(Grenade::accepted(&frag, items::grenade(), items::FRAG, frag.input_clock, 0));
        let request = crate::game::input::decode(season3(), &Message::parse(&fixture!("season3-biovida-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        abilities.start_impact(Grenade::ability(&request, items::thrown_script(), items::BIOVIDA_BOOST, request.input_clock, 0));
        assert_eq!(abilities.healing_areas(1).len(), 1);
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(Mechanic::DeployedField(field)) = content::get().ability(supremo).unwrap().mechanic else { panic!("Supremo") };
        abilities.field = Some(Field::accepted(supremo, field, Id { low: 42, ..LOCAL_PLAYER }, [0.; 3], 0));
        let areas = abilities.healing_areas(1);
        assert_eq!(areas.len(), 2);
        assert!(areas.iter().any(|area| Some(area.heal) == items::thrown_script().area_heal));
        assert!(areas.iter().any(|area| Some(area.heal) == field.area_heal));
    }

    #[test]
    fn joining_during_flight_or_on_the_ground_gets_the_active_grenade_and_expiry_removes_it() {
        for (build, frame, object) in [(season2(), fixture!("season2-frag-throw-input"), fixture!("season2-grenade-object-request-raw")),
            (season3(), fixture!("season3-frag-throw-input"), fixture!("season3-grenade-object-request-raw"))] {
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            ids.add(&crate::game::match_info::practice_ids());
            let mut practice = Gameplay::default();
            practice.on_player_ready(build, &ids, 0).unwrap();
            practice.on_loadout(build, content::get().loadouts[0].id.into(), &mut ids).unwrap();
            practice.on_input(build, &Message::parse(&frame).unwrap().body, &mut ids, 100).unwrap();
            let active = practice.player.abilities.grenades[0].clone();
            assert!(practice.player.abilities.ongoing(101).iter().any(|shown| matches!(shown, Shown::Thrown { .. })));
            practice.tick(build, &mut ids, active.grenade.handover_at);
            let abilities = &mut practice.player.abilities;
            let ground = abilities.ongoing(active.grenade.handover_at + 1);
            assert!(!ground.iter().any(|shown| matches!(shown, Shown::Thrown { .. })));
            assert!(ground.iter().any(|shown| matches!(shown, Shown::Grenade { server_clock, .. } if *server_clock == active.grenade.handover_at + 1)));
            let mut request = ObjectRequest::parse(build, &object, LOCAL_PLAYER).unwrap();
            request.source = abilities.grenades[0].impact.unwrap();
            assert!(abilities.on_object(build, &ObjectRequest { bound: true, ..request }, &mut ids).is_err());
            let reply = abilities.on_object(build, &request, &mut ids).unwrap().unwrap();
            assert_eq!(opcodes(&reply), [build.events.id_table, build.events.object_state]);
            assert!(abilities.on_object(build, &request, &mut ids).unwrap().is_none());
            let canonical = abilities.grenades[0].object.unwrap();
            assert_eq!(canonical, active.grenade.world_object(request.object, request.source));
            assert_ne!(canonical.position, [1., 2., 3.], "the client's requested position never replaces the server trajectory");
            assert!(abilities.ongoing(active.grenade.handover_at + 1).iter().any(|shown| matches!(shown, Shown::GrenadeObject(_))));
            let reply = practice.tick(build, &mut ids, active.grenade.explode_at);
            assert!(opcodes(&reply).contains(&build.events.object_removal));
            assert!(practice.player.abilities.grenades.is_empty());
            assert!(!practice.player.abilities.ongoing(active.grenade.explode_at).iter().any(|shown| matches!(shown, Shown::Thrown { .. } | Shown::Grenade { .. })));
            assert!(practice.player.abilities.on_object(build, &request, &mut ids).is_err());
        }
    }
}
