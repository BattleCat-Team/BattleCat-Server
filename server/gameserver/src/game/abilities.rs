//! Ability uses, object lifetimes and refills; mechanics come from data/content.

use crate::build::Build;
use crate::content::{self, Ammo, Mechanic};
use crate::game::actions::{SkillCooldownAction, ThrowRequest};
use crate::game::events;
use crate::game::inventory::{self, Inventory};
use crate::game::remote_player::Shown;
use crate::game::skills::{self, Deployment, EquippedSkill, Field, Grenade, ObjectRequest, StartRequest, UserStatus};
use crate::game::skills::MineEvent;
use crate::game::world::LOCAL_PLAYER;
use crate::wire::{Id, IdTable};

const MAX_ACTIVE_GRENADES: usize = 16;
/// After a timed ultimate ends, its object waits at most this long for the client's weapon change.
const OBJECT_REMOVAL_DELAY_MS: u64 = 1000;
/// The impact graph must exist on the client before its node can receive a pulse.
const FIRST_PULSE_DELAY_MS: u64 = 500;
/// A pulsing graph starts its own cooldown when its duration ends; a stop any earlier prevents that.
const PULSE_GRAPH_GRACE_MS: u64 = 1000;
/// Let the observer's variable listener run while its charge entity still exists.
const C4_TRIGGER_DELAY_MS: u64 = 100;

// How the Spiderbot follows its controller (server policy).
/// A controller position older than this restarts the velocity estimate.
const VELOCITY_WINDOW_MS: u64 = 500;
/// The newest controller velocity's weight in the smoothed estimate.
const VELOCITY_SMOOTHING: f32 = 0.2;
/// The bot runs at least fast enough to cover a new leg in this time, s.
const LEG_S: f32 = 1.2;
/// It starts running once its controller is this much farther than `stop_distance`, m.
const START_MARGIN: f32 = 1.;
/// It plans again after `REPLAN_MS` when its goal moved more than `REPLAN_SHIFT`, and after `REPLAN_LIMIT_MS` at the latest.
const REPLAN_MS: u64 = 400;
const REPLAN_SHIFT: f32 = 1.5;
const REPLAN_LIMIT_MS: u64 = 1500;
/// A goal closer than this is not worth a plan, m.
const MIN_LEG: f32 = 0.3;
/// The bot runs this much faster than its controller to keep up, and never slower than `MIN_RUN_SPEED` m/s.
const PACE_MARGIN: f32 = 1.15;
const MIN_RUN_SPEED: f32 = 2.5;
/// The former owner's client creates a hijacked device again this long after removing it.
const VIEW_CHANGE_DELAY_MS: u64 = 250;

/// An event that charges the Ultra; `Objective` carries a game mode's own charge (`ultimate_settings.juice`).
#[derive(Debug, Clone, Copy)]
pub enum ChargeEvent { Kill, DamageAssist, KillAssist, SkillDestroyed, Objective(i32) }

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ActiveGrenade {
    pub grenade: Grenade,
    request: ThrowRequest,
    clock: u64,
    impact: Option<Id>,
    impact_reported: bool,
    object: Option<crate::game::object_state::WorldSkillObject>,
    /// When the next sonar pulse is created.
    next_pulse: u64,
    next_fire: u64,
    /// When a mine's graph next waits for the server.
    next_poll: u64,
    /// A detonated smoke grenade stays until its cloud clears: the impact graph requests its volume object later.
    cloud_until: Option<u64>,
}

impl ActiveGrenade {
    pub(super) fn is_catchable(&self, now: u64) -> bool {
        self.grenade.self_status.is_none()
            && self.grenade.pulse.is_none()
            && (self.impact.is_none()
                || (now < self.grenade.explode_at
                    && self.grenade.area_heal.is_none()
                    && self.grenade.firebomb.is_none()
                    && !matches!(self.grenade.effect, crate::content::GrenadeEffect::Mine(_))))
    }

    pub(super) fn flight_segment(&self, prev_now: u64, now: u64) -> ([f32; 3], [f32; 3]) {
        if self.impact.is_some() {
            let pos = self.grenade.position();
            return (pos, pos);
        }
        let flight = self.request.end.elapsed_ms.max(0) as u64;
        let start = self.grenade.handover_at.saturating_sub(flight);
        skills::ads::flight_segment(self.request.origin, self.request.end.position, start, self.grenade.handover_at, prev_now, now)
    }

    pub(super) fn flying_projectile(&self) -> bool { self.impact.is_none() && self.request.object_ids[1] != Id::NULL }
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
    /// Who heals instead of the owner when a rival took the device over.
    pub taken_by: Option<(usize, Option<crate::game::team::Team>)>,
}

/// The waypoints a Spiderbot still has to reach, the goal they were planned for and when.
#[derive(Debug, Clone, Default, PartialEq)]
struct BotRoute {
    path: Vec<[f32; 3]>,
    goal: [f32; 3],
    planned_at: u64,
    plan_id: u64,
    /// The speed of the current plan, and the controller's last position, time and velocity (x, z).
    speed: f32,
    seen: [f32; 3],
    seen_at: u64,
    velocity: [f32; 2],
}

/// Victim-side active Shock Wire status/slow effect (`Skill016`), independent of Lockout/EMP disruption.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ShockVictim {
    pub owner: usize,
    pub instance: Id,
    pub status_action: Id,
    pub status_script: Id,
    pub effect_script: Id,
    pub graph: Option<Id>,
    pub effect_graph: Option<Id>,
    pub shocked: bool,
    pub next_damage_at: u64,
}

#[derive(Debug, Default, Clone, Copy)]
struct TransientClock(u64);

impl PartialEq for TransientClock {
    fn eq(&self, _: &Self) -> bool { true }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Abilities {
    refill: Option<Refill>,
    ultimate_charge: i32,
    /// The mode's charge rules, where they replace the build's.
    pub(super) charge_rules: Option<crate::build::UltimateCharge>,
    pulses: i32,
    /// Sequence of the newest processed owned throw, including attempts during cooldown.
    pub(super) thrown: Option<u32>,
    pub(super) grenades: Vec<ActiveGrenade>,
    /// Ground grenades whose fuse ended, for the world to resolve their blast.
    detonated: Vec<Grenade>,
    /// EMP grenades that went off, for the world's next disruption pass.
    emp_pulses: Vec<Grenade>,
    /// Flashbangs that went off, for the world to start the look-at script on those they may blind.
    /// Detonated flashbangs with their impact graphs.
    flashes: Vec<(Grenade, Id)>,
    /// Smoke clouds this player's grenades left, until they clear.
    smoke_clouds: Vec<(Grenade, u64)>,
    pub(super) projectiles: Vec<skills::ballistic::Flight>,
    /// The Rev Meter's signature-weapon rate-of-fire bonus when the last skill request arrived.
    pub(super) rev_rpm: f32,
    pub(super) deployment: Option<Deployment>,
    /// Recalled devices that are breaking apart, and when they are removed.
    leaving: Vec<(Deployment, u64)>,
    /// Where a standing Spiderbot is running.
    bot_route: BotRoute,
    /// Whose device this player's client believes it is (a connection), and the change it still awaits.
    view_owner: Option<(Id, usize)>,
    pending_view: Option<(usize, u64)>,
    pub(super) equipped: Option<EquippedSkill>,
    firing: Option<skills::fire::Firing>,
    fire_credit: Option<u64>,
    pub(super) field: Option<Field>,
    /// The running ability whose deployment its user's client starts, such as a held shield.
    pub(super) ability_field: Option<Field>,
    pending_shock_punch: Option<(Id, Id, content::ShockPunch)>,
    pub(super) status: Option<UserStatus>,
    /// An ended ultimate whose skill object goes with the client's next weapon change.
    pub(super) object_removal: Option<(EquippedSkill, u64)>,
    pub(super) ultra_refill: Option<UltraRefill>,
    /// The deployed ability's item instance and the time it is refilled.
    pub(super) deployment_refill: Option<(Id, u64)>,
    /// The area weapon's accepted shot the world has yet to resolve, and the latest shot's time.
    area_shot: Option<content::AreaWeapon>,
    last_area_shot: Option<u64>,
    pub(super) gadget_refill_at: Option<u64>,
    /// New abilities and ultimates are refused before this server clock.
    locked_until: u64,
    /// Hijack answers no request before this server clock.
    hijack_ready_at: u64,
    /// The round's rules disable abilities.
    withheld: bool,
    /// DedSec's Fabricator passive prints a new gadget on a timer when empty.
    fabricator: bool,
    pub(super) flash_shield: Option<skills::FlashShield>,
    flash_shield_position: [f32; 3],
    flash_shield_flashes: Vec<skills::flash_shield::FlashPulse>,
    pub(super) shock_wire: skills::ShockWireState,
    pub(super) shock_victim: Option<ShockVictim>,
    last_clock: TransientClock,
    /// What other players have yet to see of these uses.
    shown: Vec<Shown>,
    /// What became of the owner's latest throws, for the log.
    uses: Vec<ThrowUse>,
    shield_ends: Vec<ShieldEnd>,
    /// The latest logged throws: clients repeat a throw until it is confirmed.
    logged_uses: Vec<(u32, &'static str)>,
}

/// What the server made of a throw the client reported.
#[derive(Debug, Clone, PartialEq)]
pub struct ThrowUse {
    pub item: Id,
    pub sequence: u32,
    pub outcome: &'static str,
    pub origin: [f32; 3],
    pub end: [f32; 3],
    /// Milliseconds until the ability is refilled, when the throw was handled.
    pub refill_in: Option<u64>,
    pub locked: bool,
}

/// A Flash Shield that ended, for the log.
#[derive(Debug, Clone, PartialEq)]
pub struct ShieldEnd {
    pub reason: &'static str,
    /// The item type whose drawing ended it.
    pub drawn: Option<Id>,
    pub lasted_ms: u64,
    pub sidearm: Option<Ammo>,
}

/// What decides whether the owner can use the ability.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Readiness {
    pub ability: Option<Id>,
    /// The server clock at which it is refilled; None when it is ready.
    pub refill_at: Option<u64>,
    pub locked_until: u64,
    pub withheld: bool,
    pub deployed: bool,
}

/// How many logged throws are remembered.
const LOGGED_USES: usize = 16;

impl Abilities {
    pub fn readiness(&self, inventory: &Inventory) -> Readiness {
        Readiness { ability: inventory.ability().map(|(_, item_type)| item_type), refill_at: self.deployment_refill.map(|(_, at)| at),
            locked_until: self.locked_until, withheld: self.withheld, deployed: self.deployment.is_some() }
    }

    pub fn take_shield_ends(&mut self) -> Vec<ShieldEnd> { std::mem::take(&mut self.shield_ends) }

    fn log_shield_end(&mut self, reason: &'static str, drawn: Option<Id>, inventory: Option<&Inventory>, now: u64) {
        let Some(shield) = self.flash_shield else { return };
        self.shield_ends.push(ShieldEnd { reason, drawn, lasted_ms: now.saturating_sub(shield.started_at),
            sidearm: inventory.and_then(Inventory::sidearm_weapon).map(|weapon| weapon.ammo) });
    }

    pub fn take_uses(&mut self) -> Vec<ThrowUse> { std::mem::take(&mut self.uses) }

    fn log_use(&mut self, request: &ThrowRequest, outcome: &'static str, now: u64) {
        let sequence = request.echo.sequence;
        if self.logged_uses.contains(&(sequence, outcome)) { return; }
        if self.logged_uses.len() == LOGGED_USES { self.logged_uses.remove(0); }
        self.logged_uses.push((sequence, outcome));
        self.uses.push(ThrowUse { item: request.item, sequence, outcome, origin: request.origin, end: request.end.position,
            refill_in: self.deployment_refill.filter(|&(_, at)| at != u64::MAX).map(|(_, at)| at.saturating_sub(now)), locked: self.locked(now) });
    }

    pub fn refill(&self) -> Option<Refill> { self.refill }

    pub fn take_shock_punch(&mut self, now: u64) -> Option<(Id, Id, content::ShockPunch)> {
        if let Some(pulse) = self.pending_shock_punch.take() { return Some(pulse); }
        let field = self.ability_field.as_mut()?;
        Some((field.instance, field.item_type(), field.take_shock_punch(now)?))
    }

    /// Answers the ability field graph's integer wait in this client and every other.
    pub fn answer_field(&mut self, build: &Build, instance: Id, node: i32, value: i32, ids: &IdTable) -> Vec<u8> {
        self.shown.push(Shown::FieldAnswer { instance, node, value });
        events::wait_for_source_int(build, LOCAL_PLAYER, instance, node, value, ids)
    }

    pub fn set_fabricator(&mut self, enabled: bool) {
        self.fabricator = enabled;
        if !enabled && self.refill.is_none() { self.gadget_refill_at = None; }
    }

    pub fn set_refill(&mut self, refill: Option<Refill>) {
        self.refill = refill;
        if refill.is_some() { (self.deployment_refill, self.ultra_refill, self.gadget_refill_at) = (None, None, None); }
    }

    pub fn new(refill: Option<Refill>) -> Self {
        Self { refill, ultimate_charge: 0, charge_rules: None, pulses: 0, thrown: None, grenades: Vec::new(), detonated: Vec::new(), emp_pulses: Vec::new(), flashes: Vec::new(), smoke_clouds: Vec::new(), projectiles: Vec::new(), rev_rpm: 0., deployment: None, leaving: Vec::new(),
            bot_route: BotRoute::default(), view_owner: None, pending_view: None,
            equipped: None, firing: None, fire_credit: None, field: None, ability_field: None, pending_shock_punch: None, status: None, object_removal: None,
            ultra_refill: None, deployment_refill: None, area_shot: None, last_area_shot: None, gadget_refill_at: None, locked_until: 0, hijack_ready_at: 0, withheld: false, fabricator: false,
            flash_shield: None, flash_shield_position: [0.; 3], flash_shield_flashes: Vec::new(),
            shock_wire: skills::ShockWireState::default(), shock_victim: None, last_clock: TransientClock(0), shown: Vec::new(),
            shield_ends: Vec::new(), uses: Vec::new(), logged_uses: Vec::new() }
    }

    /// Publishes charge for newly granted skills; only a faction change resets native match charge.
    pub fn select_ultimate(&mut self, build: &Build, ultimate: Id, faction_changed: bool, ids: &IdTable) -> Vec<u8> {
        let Some(maximum) = maximum_charge(ultimate) else { self.ultimate_charge = 0; return Vec::new(); };
        let Some(rules) = self.charge_rules.or(build.ultimate_charge).filter(|_| self.refill.is_none()) else {
            self.ultimate_charge = maximum;
            return Vec::new();
        };
        if faction_changed { self.ultimate_charge = rules.starting_charge.min(maximum); }
        events::ultimate_snapshot(build, LOCAL_PLAYER, self.ultimate_charge, ids)
    }

    /// Empties the Ultra charge, as when the teams swap sides (`ConsumePlayerUltimateCharge`).
    pub fn drain_charge(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        if std::mem::replace(&mut self.ultimate_charge, 0) == 0 { return Vec::new(); }
        events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids)
    }

    pub fn add_charge(&mut self, build: &Build, inventory: &Inventory, event: ChargeEvent, ids: &IdTable) -> Vec<u8> {
        let Some(rules) = self.charge_rules.or(build.ultimate_charge).filter(|_| self.refill.is_none() && self.equipped.is_none_or(|skill| skill.ability_cooldown().is_some())
            && self.field.is_none_or(Field::deployed)) else { return Vec::new(); };
        let Some(maximum) = inventory.skill_items().and_then(|skills| maximum_charge(skills[0].1)) else { return Vec::new(); };
        let amount = match event {
            ChargeEvent::Kill => rules.kill,
            ChargeEvent::DamageAssist => rules.damage_assist,
            ChargeEvent::KillAssist => rules.kill_assist,
            ChargeEvent::SkillDestroyed => rules.skill_destroyed,
            ChargeEvent::Objective(amount) => amount,
        };
        let charge = self.ultimate_charge.saturating_add(amount).min(maximum);
        if charge == self.ultimate_charge { return Vec::new(); }
        self.ultimate_charge = charge;
        events::ultimate_snapshot(build, LOCAL_PLAYER, charge, ids)
    }

    pub fn minimum_health(&self, maximum: f32, now: u64) -> f32 {
        self.field.map_or(0., |field| field.minimum_health(maximum, now))
    }

    pub fn track_pending_field_position(&mut self, position: [f32; 3]) {
        if let Some(field) = self.field.as_mut() { field.track_pending_position(position); }
    }

    /// `aiming`: the shield graph flashes on `ShootPressed` only while its user is not aiming; aimed
    /// presses fire the sidearm, but the network-synced listener still reports them.
    pub fn on_node_finished(&mut self, build: &Build, request: skills::NodeFinished, ids: &IdTable, now: u64, aiming: bool) -> Vec<u8> {
        let quick_trigger = self.grenades.iter().any(|active| active.grenade.waiting_c4()
            && active.impact == Some(request.instance)
            && matches!(active.grenade.effect, content::GrenadeEffect::C4(c4) if request.node == c4.quick_trigger_node));
        if quick_trigger { return self.trigger_c4(build, ids, now); }
        if let Some(shield) = self.flash_shield.as_mut().filter(|s| s.matches_flash_node(build, request.instance, request.node)) {
            if aiming { return shield.refuse_flash(build, LOCAL_PLAYER, request.node, ids); }
            if let Some(frames) = shield.trigger_flash(build, LOCAL_PLAYER, ids, now) {
                self.flash_shield_flashes.push(shield.config.flash);
                return frames;
            }
            return shield.refuse_flash(build, LOCAL_PLAYER, request.node, ids);
        }
        let Some(field) = self.field.as_mut().filter(|field|
            field.instance == request.instance && field.deploy_node() == Some(request.node)) else { return Vec::new(); };
        if !field.deploy(now) { return Vec::new(); }
        self.ultimate_charge = 0;
        events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids)
    }

    #[cfg(test)]
    pub fn start_impact(&mut self, grenade: Grenade) {
        let request = crate::game::input::decode(crate::build::season3(), &crate::wire::Message::parse(&fixture!("season3-biovida-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        self.grenades.push(ActiveGrenade { grenade, request, clock: 0, impact: Some(LOCAL_PLAYER), object: None, next_pulse: 0, next_fire: 0, next_poll: 0, cloud_until: None, impact_reported: false });
    }

    /// Active healing areas, including simultaneous ability and ultimate uses.
    pub fn healing_areas(&self, now: u64) -> Vec<HealingArea> {
        let mut areas = Vec::new();
        if let Some(field) = self.field && let Some((heal, remaining, at)) = field.area_heal(now) {
            areas.push(HealingArea { instance: field.instance, heal, remaining_ms: remaining, position: Some(at), taken_by: None });
        }
        if let Some(deployment) = self.deployment && let Some((heal, remaining, at)) = deployment.area_heal(now) {
            areas.push(HealingArea { instance: deployment.instance, heal, remaining_ms: remaining, position: Some(at), taken_by: deployment.taken_by() });
        }
        for active in &self.grenades {
            if let (Some(instance), Some(heal)) = (active.impact, active.grenade.area_heal)
                && now < active.grenade.explode_at {
                areas.push(HealingArea { instance, heal, remaining_ms: active.grenade.explode_at - now, position: None, taken_by: None });
            }
        }
        areas
    }

    /// The body part that names the shield this player holds, if any.
    pub fn shield_part(&self) -> Option<Id> {
        self.ability_field.and_then(Field::shield_part)
            .or_else(|| self.flash_shield.and_then(|s| s.shield_part(self.last_clock.0)))
    }

    pub(super) fn blocks_gun_fire(&self, now: u64) -> bool {
        self.holsters_primary(now) || self.status.is_some_and(|status| now < status.until && status.kind.blocks_fire)
    }

    pub(super) fn blitz_shield_active(&self) -> bool {
        self.ability_field.is_some_and(|field| field.shield_part().is_some())
    }

    pub(super) fn holsters_primary(&self, now: u64) -> bool {
        self.blitz_shield_active()
            || self.flash_shield_active(now)
            || self.equipped.is_some()
    }

    /// Bot movement uses metres per second. These scales apply to running and strafing.
    pub(super) fn bot_speed_scale(&self, now: u64) -> f32 {
        let mut scale: f32 = 1.;
        if self.blitz_shield_active() {
            scale = scale.min(0.78);
        }
        if self.flash_shield_active(now) || self.equipped.is_some_and(EquippedSkill::has_object) {
            scale = scale.min(0.65);
        } else if self.equipped.is_some_and(|skill| skill.flame().is_some()) {
            scale = scale.min(0.72);
        }
        if self.shock_victim.is_some() {
            scale = scale.min(0.55);
        }
        scale
    }

    /// The granted ability `(instance, item_type)` when it is off cooldown, supported, and not locked.
    pub fn ability_ready(&self, build: &Build, inventory: &Inventory, now: u64) -> Option<(Id, Id)> {
        if self.locked(now) || self.deployment_refill.is_some() || self.ability_field.is_some() { return None; }
        let (item, item_type) = inventory.ability()?;
        if !build.ability_mechanics.contains(&item_type) { return None; }
        let mechanic = content::get().ability(item_type)?.mechanic?;
        match mechanic {
            Mechanic::ShockWire(_) if !self.shock_wire.can_deploy(now) => None,
            Mechanic::Hijack(_) if now < self.hijack_ready_at => None,
            Mechanic::EquippedTimed(_) if self.equipped.is_none() && build.projectile_weapons.contains_key(&item_type) => Some((item, item_type)),
            Mechanic::DeployedNpc(_) | Mechanic::ThrownScript(_) | Mechanic::DeployedField(_) | Mechanic::ShockWire(_) | Mechanic::Hijack(_) => Some((item, item_type)),
            _ => None,
        }
    }

    /// The granted ultimate `(instance, item_type)` when fully charged, supported, and not active or locked.
    pub fn charge(&self) -> i32 { self.ultimate_charge }

    pub fn ultimate_ready(&self, build: &Build, inventory: &Inventory, now: u64) -> Option<(Id, Id)> {
        if self.locked(now) || self.equipped.is_some() || self.field.is_some() || self.flash_shield.is_some()
            || self.ultra_refill.is_some_and(|refill| now < refill.at) {
            return None;
        }
        let [(item, item_type), _] = inventory.skill_items()?;
        if !build.ability_mechanics.contains(&item_type) { return None; }
        let needed = maximum_charge(item_type)?;
        if self.refill.is_none() && self.ultimate_charge < needed { return None; }
        let mechanic = content::get().ability(item_type)?.mechanic?;
        match mechanic {
            Mechanic::DeployedField(_) | Mechanic::EquippedTimed(_) | Mechanic::FlashShield(_) => Some((item, item_type)),
            _ => None,
        }
    }

    /// Active Purifier flamethrower weapon type, if currently equipped.
    pub fn purifier_weapon(&self, inventory: &Inventory) -> Option<Id> {
        let skill = self.equipped?;
        skill.flame()?;
        let skills = inventory.skill_items()?;
        skills.into_iter().find(|&(item, _)| item == skill.item).map(|(_, item_type)| item_type)
    }

    /// Active ultimate item type that dies with this player (equipped ultimates, Flash Shield,
    /// or a deployed-field ultimate still in its pre-deployment activation).
    pub fn active_ultimate(&self, inventory: &Inventory, now: u64) -> Option<Id> {
        if let Some(skill) = self.equipped.filter(|skill| skill.ability_cooldown().is_none() && !skill.expired(now)) {
            return inventory.skill_items()?.into_iter().find(|&(item, _)| item == skill.item).map(|(_, item_type)| item_type);
        }
        if let Some(shield) = self.flash_shield.filter(|shield| !shield.expired(now)) {
            return Some(shield.item);
        }
        if let Some(field) = self.field.filter(|field| !field.deployed() && !field.expired(now)) {
            return Some(field.item_type());
        }
        None
    }

    /// Whether a cloak status (Digital Ghillie Suit) is currently active.
    pub fn is_cloaked(&self, now: u64) -> bool {
        self.status.is_some_and(|status| now < status.until)
    }

    pub fn flash_shield_active(&self, now: u64) -> bool {
        self.flash_shield.is_some_and(|s| !s.expired(now))
    }

    pub fn can_fire_sidearm(&self, aiming: bool, now: u64) -> bool {
        self.flash_shield.is_some_and(|s| s.can_fire_sidearm(aiming, now))
    }

    /// Melee damage and weapon item type credited to the held shield, if any.
    pub fn shield_melee(&self, base_damage: f32, ability_item_type: Option<Id>) -> (f32, Id) {
        if let Some(shield) = self.flash_shield.filter(|s| s.shield_part(self.last_clock.0).is_some()) {
            return shield.melee_credit(base_damage);
        }
        if self.ability_field.and_then(Field::shield_part).is_some() {
            return (base_damage, ability_item_type.unwrap_or(Id::NULL));
        }
        (base_damage, Id::NULL)
    }

    pub fn take_flash_shield_flashes(&mut self) -> Vec<skills::flash_shield::FlashPulse> {
        std::mem::take(&mut self.flash_shield_flashes)
    }

    pub fn take_area_damage(&mut self, now: u64) -> Vec<(Id, Id, content::AreaDamage, [f32; 3])> {
        let mut areas: Vec<_> = [&mut self.field, &mut self.ability_field].into_iter().filter_map(Option::as_mut)
            .filter_map(|field| field.take_area_damage(now).map(|(area, position)| (field.instance, field.item_type(), area, position))).collect();
        for active in &mut self.grenades {
            if let Some(instance) = active.impact && let Some((area, _)) = active.grenade.area_damage()
                && now < active.grenade.explode_at && now >= active.next_fire {
                active.next_fire = now + area.tick_ms;
                areas.push((instance, active.grenade.weapon(), area, active.grenade.position()));
            }
        }
        areas
    }

    pub fn show_status(&mut self, shown: Shown) { self.shown.push(shown); }

    pub(super) fn last_clock(&self) -> u64 { self.last_clock.0 }

    pub fn active_shock_wires(&self) -> &[skills::WireObject] {
        self.shock_wire.active_wires()
    }

    pub fn has_pending_shock_wire_raycasts(&self) -> bool {
        self.shock_wire.has_pending_raycasts()
    }

    pub fn resolve_shock_wires(&mut self, build: &Build, collision: Option<&crate::game::collision::Collision>,
        floor: Option<&crate::game::navigation::Navigation>, ids: &IdTable) -> Vec<u8> {
        self.shock_wire.resolve_raycasts(build, collision, floor, ids)
    }

    pub fn damage_shock_wire(&mut self, build: &Build, object: Id, amount: f32, ids: &IdTable, now: u64) -> (bool, Vec<u8>) {
        let (destroyed, frames, shown) = self.shock_wire.damage_wire(build, object, amount, ids, self.refill, now);
        self.shown.extend(shown);
        (destroyed, frames)
    }

    pub fn take_shock_wire(&mut self, build: &Build, object: Id, ids: &IdTable, now: u64) -> Option<(skills::WireObject, Vec<u8>)> {
        let (wire, frames, shown) = self.shock_wire.take_wire(build, object, ids, self.refill, now)?;
        self.shown.extend(shown);
        Some((wire, frames))
    }

    pub fn insert_hijacked_shock_wire(&mut self, build: &Build, wire: skills::WireObject, new_object: Id, new_source: Id, ids: &mut IdTable) -> Vec<u8> {
        let (frames, shown) = self.shock_wire.insert_hijacked(build, wire, new_object, new_source, ids);
        self.shown.extend(shown);
        frames
    }

    pub(super) fn intercept_grenade(&mut self, build: &Build, index: usize, ids: &IdTable) -> Vec<u8> {
        if self.grenades[index].impact.is_some() {
            self.remove_grenade(build, index, ids)
        } else {
            self.grenades.remove(index);
            Vec::new()
        }
    }

    pub(super) fn intercept_flying_deployment(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        let Some(mut deployment) = self.deployment.filter(Deployment::flying) else {
            return Vec::new();
        };
        self.deployment = None;
        deployment.cancel(now);
        let delay = deployment.refill_delay(self.refill);
        if let Some((_, at)) = &mut self.deployment_refill { *at = now + delay; }
        let mut frames = skills::stop(build, LOCAL_PLAYER, deployment.instance, ids);
        if let Some(script) = deployment.cooldown_script()
            && inventory.ability().is_some()
        {
            frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script, delay as f32 / 1000., ids).unwrap_or_default());
        }
        self.shown.push(Shown::DeploymentRemoved(deployment));
        frames
    }

    /// The ADS graph's owner listener ("Listen for owner change when hijacked") cancels the skill and starts the
    /// normal cooldown (`Skill017_Cooldown`). Only the original server sees the owner change, so the server ends the
    /// deploy graph, removes the device and starts the owner's cooldown itself.
    pub(super) fn cancel_hijacked_ads(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Option<Vec<u8>> {
        let deployment = self.deployment.filter(|d| d.kill_on_hijack())?;
        Some(self.cancel_deployment(deployment, deployment.refill_delay(self.refill), deployment.cooldown_script(), build, inventory, ids, now))
    }

    /// Holding the ability button takes the device back: the owner's graph finishes its `CancelSkill` node and then
    /// waits for the server to remove the device and start the cooldown.
    pub(super) fn recall_deployment(&mut self, build: &Build, inventory: &mut Inventory, request: skills::NodeFinished, ids: &mut IdTable, now: u64) -> Option<Vec<u8>> {
        let mut deployment = self.deployment.filter(|d| d.recalled(request))?;
        let cooldown = deployment.recall_delay(self.refill);
        // Its graph ends before it starts a cooldown of its own.
        let script = Some(deployment.equip_script());
        if !deployment.linked() || !deployment.breaks_apart() { return Some(self.cancel_deployment(deployment, cooldown, script, build, inventory, ids, now)); }
        self.deployment = None;
        deployment.cancel(now);
        let mut frames = deployment.break_apart(build, inventory.instance(), ids);
        frames.extend(self.start_ability_cooldown(cooldown, script, build, inventory, ids, now));
        self.shown.push(Shown::DeploymentBroken(deployment));
        self.leaving.push((deployment, now + deployment.break_ms()));
        Some(frames)
    }

    fn cancel_deployment(&mut self, mut deployment: Deployment, cooldown: u64, cooldown_script: Option<Id>, build: &Build, inventory: &mut Inventory,
        ids: &IdTable, now: u64)
        -> Vec<u8> {
        self.deployment = None;
        deployment.cancel(now);
        let mut frames = self.take_away(deployment, build, ids);
        frames.extend(self.start_ability_cooldown(cooldown, cooldown_script, build, inventory, ids, now));
        frames
    }

    /// Ends a device's graph and removes it from every client.
    fn take_away(&mut self, deployment: Deployment, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames = skills::stop(build, LOCAL_PLAYER, deployment.instance, ids);
        frames.extend(deployment.remove(build, LOCAL_PLAYER, ids));
        self.shown.push(Shown::DeploymentRemoved(deployment));
        frames
    }

    fn start_ability_cooldown(&mut self, cooldown: u64, script: Option<Id>, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        if let Some((item, _)) = inventory.ability() {
            self.deployment_refill = Some((item, now + cooldown));
        }
        script.and_then(|script| SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script, cooldown as f32 / 1000., ids))
            .unwrap_or_default()
    }

    pub fn take_shown(&mut self) -> Vec<Shown> {
        std::mem::take(&mut self.shown)
    }

    pub fn damage_deployment(&mut self, damage: f32, now: u64) -> bool {
        let deployment = self.deployment.as_mut().expect("validated deployment hit");
        let destroyed = deployment.damage(damage, now);
        let delay = deployment.refill_delay(self.refill);
        if let Some((_, at)) = self.deployment_refill.as_mut()
            .filter(|_| !deployment.cooldown_started() && !deployment.starts_cooldown_on_deploy()) {
            *at = deployment.refill_at(delay);
        }
        if deployment.linked() { self.shown.push(Shown::DeploymentHealth(*deployment)); }
        destroyed
    }

    pub fn track_turret(&mut self, config: content::Turret, target: Option<(usize, [f32; 3])>, target_entity: Option<(Id, [f32; 3])>, now: u64)
        -> (Option<super::npc::WeaponAim>, Option<[f32; 3]>) {
        let device = self.deployment.as_mut().expect("a standing turret");
        let (point, ray) = device.track_target(config, target, now);
        let aim = point.zip(target_entity).map(|(point, (target, position))| super::npc::WeaponAim {
            target, offset: std::array::from_fn(|i| point[i] - position[i]),
        });
        self.shown.push(Shown::DeploymentAim(*device, aim));
        (aim, ray)
    }

    /// Steps a standing Spiderbot along its path toward `target` (its controller's feet). The owner's
    /// client gets any new plan now and the other views through `shown`.
    ///
    /// It starts running when the controller is more than `stop_distance + START_MARGIN` away and keeps
    /// following until it is within `stop_distance`: toward where the controller is heading, to a point
    /// `follow_distance` from them, at the controller's pace or what covers the leg in `LEG_S`.
    pub fn steer_deployment(&mut self, build: &Build, target: [f32; 3], collision: Option<&crate::game::collision::Collision>,
        navigation: Option<&crate::game::navigation::Navigation>, now: u64, ids: &IdTable) -> Vec<u8> {
        use crate::game::{npc::MotionPlan, pathing};
        let Some(deployment) = self.deployment.as_mut() else { return Vec::new() };
        let Some(bot) = deployment.spiderbot() else { return Vec::new() };
        let route = &mut self.bot_route;
        if route.plan_id == 0 && !deployment.ready_to_move(now) { return Vec::new(); }
        // The controller's smoothed velocity, to aim ahead of them.
        let dt = now.saturating_sub(route.seen_at);
        if route.seen_at != 0 && (1..=VELOCITY_WINDOW_MS).contains(&dt) {
            let instant = [(target[0] - route.seen[0]) / (dt as f32 / 1000.), (target[2] - route.seen[2]) / (dt as f32 / 1000.)];
            for (velocity, instant) in route.velocity.iter_mut().zip(instant) { *velocity += (instant - *velocity) * VELOCITY_SMOOTHING; }
        } else if dt > VELOCITY_WINDOW_MS || route.seen_at == 0 { route.velocity = [0.; 2]; }
        (route.seen, route.seen_at) = (target, now);
        let arrived = deployment.advance(&mut route.path, route.speed, now);
        let pos = deployment.position();
        let flat = |a: [f32; 3], b: [f32; 3]| (a[0] - b[0]).hypot(a[2] - b[2]);
        let distance = flat(pos, target);
        let same_floor = (pos[1] - target[1]).abs() <= 1.5;
        let stop = same_floor && distance <= bot.stop_distance && !route.path.is_empty();
        if stop || arrived { route.path.clear(); }
        let plan = if stop {
            route.plan_id += 1;
            Some(MotionPlan::stop(deployment.entity, route.plan_id, pos, deployment.yaw()))
        } else if route.path.is_empty() && same_floor && distance <= bot.stop_distance + START_MARGIN {
            None
        } else {
            // Route directly to the controller's actual walkable feet position (no wall-piercing velocity lead),
            // then trim the final segment so the bot stops `follow_distance` away.
            let goal = target;
            let since = now.saturating_sub(route.planned_at);
            let stale = (route.path.is_empty() && (route.plan_id == 0 || since >= REPLAN_MS))
                || since >= REPLAN_LIMIT_MS || (since >= REPLAN_MS && flat(goal, route.goal) > REPLAN_SHIFT);
            if stale && (!same_floor || distance > MIN_LEG) {
                let mut path = navigation.map_or_else(|| pathing::route(collision, pos, goal), |mesh| mesh.route(pos, goal));
                if path.is_empty() && navigation.is_some() {
                    // Fall back to direct collision-aware pathing if the bot or controller is off-navmesh or across a ledge.
                    path = pathing::route(collision, pos, goal);
                }
                // Trim the tail of the path so the bot stops `follow_distance` short of the controller.
                if let Some(&last) = path.last() {
                    let prev = if path.len() >= 2 { path[path.len() - 2] } else { pos };
                    let seg = flat(prev, last);
                    if seg > bot.follow_distance {
                        let keep = (seg - bot.follow_distance) / seg;
                        let trimmed = [
                            prev[0] + (last[0] - prev[0]) * keep,
                            prev[1] + (last[1] - prev[1]) * keep,
                            prev[2] + (last[2] - prev[2]) * keep,
                        ];
                        *path.last_mut().unwrap() = trimmed;
                    } else if path.len() >= 2 && flat(prev, goal) <= bot.stop_distance {
                        path.pop();
                    }
                }
                route.path = path;
                route.goal = goal;
                route.planned_at = now;
                route.plan_id += 1;
                let pace = route.velocity[0].hypot(route.velocity[1]) * PACE_MARGIN;
                route.speed = pace.max(distance / LEG_S).clamp(bot.speed.min(MIN_RUN_SPEED), bot.speed);
                Some(if route.path.is_empty() {
                    MotionPlan::stop(deployment.entity, route.plan_id, pos, deployment.yaw())
                } else {
                    MotionPlan::through(deployment.entity, route.plan_id, pos, &route.path, route.speed, deployment.yaw(), None)
                })
            } else { None }
        };
        let Some(plan) = plan else { return Vec::new() };
        self.shown.push(Shown::DeploymentMoved(*deployment, plan.clone()));
        if self.pending_view.is_some() { Vec::new() } else { plan.encode(build, ids, MotionPlan::MIN_ELAPSED_MS) }
    }

    /// The owner's own client must see the device under its new controller: the connection it believes
    /// owns it now (`None`: the owner) and whether it has to be removed for that (and created again later).
    pub fn view_change(&mut self, owner: usize, controller: usize, now: u64) -> bool {
        // The belief belongs to one device: a new device starts as its owner's.
        let instance = self.deployment.map(|deployment| deployment.instance);
        let seen = self.view_owner.filter(|&(device, _)| Some(device) == instance).map_or(owner, |(_, seen)| seen);
        if seen == controller && self.pending_view.is_none() { return false; }
        self.pending_view = Some((controller, now + VIEW_CHANGE_DELAY_MS));
        true
    }

    /// The controller the owner's client has to be shown the device under, once it is time.
    pub fn due_view(&self, now: u64) -> Option<usize> {
        self.pending_view.filter(|&(_, at)| now >= at).map(|(controller, _)| controller)
    }

    pub fn view_done(&mut self, controller: usize, now: u64) {
        self.view_owner = self.deployment.map(|deployment| (deployment.instance, controller));
        self.pending_view = None;
        if let Some(deployment) = self.deployment.as_mut() { deployment.restart_animation(now); }
    }

    /// The first hijack ends the owner's use of a device whose cooldown the server starts; nothing that happens to
    /// the device afterwards, another hijack included, changes it. Returns that cooldown's script and length when it starts.
    pub fn take_over_deployment(&mut self, by: usize, team: Option<crate::game::team::Team>, now: u64) -> (Deployment, Option<(Id, u64)>) {
        let refill = self.refill;
        let deployment = self.deployment.as_mut().expect("hijacked deployment");
        let cooldown = deployment.cooldown_script().filter(|_| !deployment.cooldown_started())
            .map(|script| (script, deployment.refill_delay(refill)));
        if let (Some((_, delay)), Some((_, at))) = (cooldown, &mut self.deployment_refill) { *at = now + delay; }
        deployment.take_over(by, team);
        self.shown.push(Shown::DeploymentTeam(*deployment));
        (*deployment, cooldown)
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
        shown.extend([self.field, self.ability_field].into_iter().flatten().filter(|field| !field.expired(now)).map(Shown::Field));
        shown.extend([self.field, self.ability_field].into_iter().flatten().filter_map(|field| field.object().map(Shown::FieldObject)));
        if let Some(shield) = self.flash_shield.filter(|s| !s.expired(now)) {
            shown.push(Shown::FlashShield(shield, self.flash_shield_position));
        }
        if let Some(status) = self.status {
            shown.push(Shown::Status(UserStatus { remaining_ms: status.until.saturating_sub(now), ..status }));
        }
        shown.extend(self.shock_wire.active_wires().iter().map(|wire| Shown::ShockWire { wire: *wire, owner: LOCAL_PLAYER }));
        shown
    }

    /// Tracks a supported, owned equipment graph. Its prediction already runs in the client.
    pub fn on_skill_start(&mut self, build: &Build, inventory: &mut Inventory, request: &StartRequest, ids: &mut IdTable,
        now: u64, position: [f32; 3]) -> Option<Vec<u8>> {
        if request.instance.high == LOCAL_PLAYER.high || ids.index(request.instance).is_some() {
            return None;
        }
        let skills = inventory.skill_items()?;
        let (_, ultimate_type) = skills[0];
        if let Some(Mechanic::FlashShield(config)) = content::get().ability(ultimate_type).and_then(|a| a.mechanic)
            && config.matches_start(request)
            && build.ability_mechanics.contains(&ultimate_type)
        {
            self.last_clock = TransientClock(now);
            let mut frames = events::announce(build, ids, &[config.deploy_script, config.equip_script, config.module, ultimate_type, request.instance]);
            let busy = self.locked(now)
                || self.flash_shield.is_some()
                || self.equipped.is_some()
                || self.field.is_some()
                || (self.refill.is_none() && self.ultimate_charge < config.charge)
                || self.ultra_refill.is_some_and(|refill| now < refill.at);
            if busy {
                frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
                return Some(frames);
            }
            frames.extend(request.message(ids, build));
            let shield = skills::FlashShield::start(config, ultimate_type, request.instance, now);
            frames.extend(shield.shield_raised(LOCAL_PLAYER, ids, build));
            // NeXi2k: For anyone that finds this, apparently the XDefiant Dev team broke the 93R completely
            // when they did the S3.1 patch that also fixed some other skill bugs such as assassins but
            // also broke the 93R as the game reads the clip size as 30 bullets and reserve as 30 bullets
            // even though the 93R is not able to be reloaded which indicates that they wanted to balance
            // change the ultra to have 30 in the clip and 30 in reserve but never finished it which made
            // the 93R now have 30 bullets less than intended. I may be wrong on this but without concrete
            // data, the GS-Commando Ultra is basically way too long for how much you can shoot with it
            // This part below changes it back that the clip size is 60 bullets and reserve is 0 bullets 
            // which it was before the S3.1 patch and is now fixed. #AbsoluteCrunchMoment
            frames.extend(events::announce(build, ids, &[skills::flash_shield::CLIP_SIZE_ATTRIBUTE]));
            frames.extend(events::attribute_bonus(build, LOCAL_PLAYER, config.charge, skills::flash_shield::CLIP_SIZE_ATTRIBUTE,
                config.sidearm.clip_bonus as f32, ids));
            frames.extend(inventory.activate_sidearm(build, LOCAL_PLAYER, config.sidearm.item, config.sidearm.ammo(), ids));
            // --
            self.ultra_refill = None;
            self.ultimate_charge = config.charge;
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, config.charge, ids));
            self.flash_shield = Some(shield);
            self.flash_shield_position = position;
            self.shown.push(Shown::FlashShield(shield, position));
            return Some(frames);
        }
        if let Some((item, item_type, deployed)) = Field::matches(request, skills)
            && build.ability_mechanics.contains(&item_type) {
            // The deploy info's transform is where the client placed it; the server's position bounds it.
            let placed = request.arguments.iter().find_map(|argument| skills::ballistic::launch(&argument.text))
                .map(|(origin, _)| origin).filter(|&origin| skills::ballistic::distance(origin, position) <= 3.).unwrap_or(position);
            let facing = request.arguments.iter().find_map(|argument| skills::ballistic::facing(&argument.text));
            let spawn = deployed.spawn_position.zip(facing)
                .map(|(spawn, facing)| std::array::from_fn(|axis| placed[axis] + facing[axis] * spawn.distance));
            let field = Field::accepted(item_type, deployed, request.instance, spawn.unwrap_or(placed), now);
            let mut frames = events::announce(build, ids, &field.resources());
            frames.extend(events::announce(build, ids, &[request.instance]));
            let busy = self.locked(now) || if let Some(charge) = field.charge() {
                self.field.is_some() || self.refill.is_none() && self.ultimate_charge < charge
                    || self.ultra_refill.is_some_and(|refill| now < refill.at)
            } else {
                self.ability_field.is_some() || self.deployment_refill.is_some()
            };
            if busy {
                frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
                return Some(frames);
            }
            // The original receiver acknowledges this predicted instance without starting it again.
            frames.extend(field.start(LOCAL_PLAYER, request.instance, ids, build));
            self.shown.push(Shown::Field(field));
            if field.cooldown_ms().is_some() {
                self.ability_field = Some(field);
                frames.extend(field.shield_raised(LOCAL_PLAYER, field.instance, ids, build));
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 0, reserve: 0 })], ids));
            } else {
                self.field = Some(field);
                self.ultra_refill = None;
                if field.deployed() {
                    // An ultimate with no activation animation spends its charge at once.
                    self.ultimate_charge = 0;
                    frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
                }
            }
            return Some(frames);
        }
        self.last_clock = TransientClock(now);
        if let Some((weapon, Mechanic::ShockWire(wire))) = granted_item(build, inventory) {
            self.shock_wire.sync_config(Some((weapon, wire)));
            if request.scripts[0] == wire.equip_script {
                let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
                if self.locked(now) || self.withheld || !self.shock_wire.can_deploy(now) {
                    frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
                } else {
                    frames.extend(request.message(ids, build));
                }
                return Some(frames);
            }
            if request.scripts[0] == wire.deploy_script || request.scripts[0] == wire.object.script {
                let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
                if self.locked(now) || self.withheld {
                    frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
                    return Some(frames);
                }
                let Ok(cooldown) = self.shock_wire.on_skill_start(weapon, wire, self.refill, request, position, now) else {
                    frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
                    return Some(frames);
                };
                frames.extend(request.message(ids, build));
                if let Some((script, cooldown_ms)) = cooldown {
                    if let Some((item, _)) = inventory.ability() {
                        self.deployment_refill = Some((item, now + cooldown_ms));
                        frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 0, reserve: 0 })], ids));
                    }
                    frames.extend(events::announce(build, ids, &[script]));
                    if request.scripts[0] == wire.deploy_script {
                        // The server's ground raycast answers the client-placed wire's child instance.
                        frames.extend(events::announce(build, ids, &[skills::first_child(request.instance)]));
                    }
                    frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script, cooldown_ms as f32 / 1000., ids).unwrap_or_default());
                }
                return Some(frames);
            }
        }
        if EquippedSkill::is_round_script(request, skills, build) {
            if let Some(skill) = self.equipped.filter(|skill| skill.can_fire(now, self.rev_rpm) && self.projectiles.len() < 16)
                && let Some(config) = skill.projectile().filter(|config| config.round_scripts[0] == request.scripts[0])
                && let Some((origin, direction)) = request.arguments.first().and_then(|argument| skills::ballistic::launch(&argument.text))
                && skills::ballistic::distance(origin, position) <= 4.
                && let Some(&(_, item_type)) = skills.iter().find(|&&(item, _)| item == skill.item)
                && let Some(flight) = skills::ballistic::Flight::new(item_type, config, origin, std::array::from_fn(|i| origin[i] + direction[i]), now) {
                self.projectiles.push(flight);
                self.fired(skill.item, now);
            }
            let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
            frames.extend(request.message(ids, build));
            return Some(frames);
        }
        // An accepted device use gets no reply: announcing its trajectory instance would make the
        // throw, which names that instance as its first object, look like a reused ID.
        if let Some((_, Mechanic::DeployedNpc(npc))) = granted_item(build, inventory)
            && (request.scripts[0] == npc.equip_script
                || (npc.trajectory_graph && request.arguments.iter().any(|arg| arg.type_name == "SkillScriptDeployInfoDataType")))
            && (self.deployment_refill.is_some() || self.locked(now))
        {
            let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
            frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
            return Some(frames);
        }
        // A use during cooldown would leave its prediction waiting for an impact graph.
        if (self.deployment_refill.is_some() || self.locked(now)) && let Some((_, Mechanic::ThrownScript(thrown))) = granted_item(build, inventory)
            && request.scripts[0] == thrown.equip_script {
            let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
            frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
            return Some(frames);
        }
        let (item, timed) = EquippedSkill::matches(request, skills)?;
        let item_type = skills.iter().find(|&&(instance, _)| instance == item)?.1;
        if !build.ability_mechanics.contains(&item_type) { return None; }
        let projectile = build.projectile_weapons.get(&item_type).copied();
        let ability_weapon = projectile.is_some_and(|p| p.cooldown_ms.is_some());
        let mut frames = events::announce(build, ids, &[request.scripts[0], request.instance]);
        if !ability_weapon && self.refill.is_none() && self.ultimate_charge < timed.charge || self.locked(now)
            || self.equipped.is_some() || if ability_weapon { self.deployment_refill.is_some() } else { self.ultra_refill.is_some_and(|refill| now < refill.at) } {
            // A rejected prediction must end too, otherwise its HUD stays active locally.
            frames.extend(skills::stop(build, LOCAL_PLAYER, request.instance, ids));
            return Some(frames);
        }
        if !ability_weapon && self.ultra_refill.take().is_some() {
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, timed.charge, ids));
        }
        frames.extend(self.remove_object(build, ids));
        // The original receiver acknowledges this predicted instance without starting it again.
        frames.extend(request.message(ids, build));
        let child = inventory.instance();
        let skill = EquippedSkill::accepted(item, request.instance, timed, now, child).with_projectile(projectile);
        if !ability_weapon { frames.extend(inventory.refill_signature(build, LOCAL_PLAYER, ids)); }
        frames.extend(events::announce(build, ids, &skill.resources()));
        frames.extend(skill.spawn(LOCAL_PLAYER, ids, build));
        self.shown.push(Shown::SkillStarted { request: request.clone(), skill });
        self.equipped = Some(skill);
        if !ability_weapon { self.ultimate_charge = 0; }
        Some(frames)
    }

    pub fn on_object(&mut self, build: &Build, request: &ObjectRequest, ids: &mut IdTable) -> anyhow::Result<Option<Vec<u8>>> {
        if ids.index(request.object).is_none() {
            for field in [&mut self.field, &mut self.ability_field].into_iter().filter_map(Option::as_mut) {
                if let Some(object) = field.accept_object(request, LOCAL_PLAYER) {
                    let mut frames = events::announce(build, ids, &[object.object]);
                    frames.extend(object.message(build, ids));
                    self.shown.push(Shown::FieldObject(object));
                    return Ok(Some(frames));
                }
            }
        }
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
        if let Some(deployment) = self.deployment && let Some(frames) = deployment.jump_object(build, request, LOCAL_PLAYER, ids) {
            self.shown.push(Shown::DeploymentJumpObject(deployment));
            return Ok(Some(frames));
        }
        if let Some((frames, shown)) = self.shock_wire.on_object(build, request, ids, self.refill, self.last_clock.0)? {
            self.shown.extend(shown);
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

    pub fn on_fire(&mut self, build: &Build, request: skills::fire::FireRequest, inventory: &Inventory, now: u64) -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        let skill = self.equipped.context("fire switch has no active ultimate")?;
        let (_, weapon) = inventory.skill_items().context("no granted skills")?[0];
        ensure!(weapon == request.weapon && !skill.expired(now) && !self.locked(now), "fire switch does not match the active ultimate");
        if let Some(&area) = build.area_weapons.get(&weapon) {
            // The shot cadence allows the same slack as other weapons' cadence checks.
            if request.firing && self.last_area_shot.is_none_or(|last| now.saturating_sub(last) as f32 >= area.interval_ms as f32 * 0.85) {
                self.last_area_shot = Some(now);
                self.area_shot = Some(area);
            }
            return Ok(());
        }
        ensure!(skill.flame().is_some(), "fire switch does not match the active flame weapon");
        if !request.firing {
            self.firing = None;
            self.fire_credit = None;
        } else if self.firing.is_none() {
            self.firing = Some(skills::fire::Firing { direction: request.direction, next_tick: now,
                authorized_until: self.fire_credit.take() });
        }
        Ok(())
    }

    /// Each fire start needs an accepted, ammunition-consuming weapon action as well as its switch.
    pub fn fired(&mut self, item: Id, now: u64) {
        let Some(skill) = self.equipped.as_mut().filter(|skill| skill.item == item) else { return; };
        skill.fired(now);
        if skill.flame().is_none() { return; }
        if let Some(firing) = self.firing.as_mut() {
            firing.authorized_until = Some(now + 300);
        } else { self.fire_credit = Some(now + 300); }
    }

    pub fn aim_flame(&mut self, origin: [f32; 3], end: [f32; 3]) {
        let delta: [f32; 3] = std::array::from_fn(|axis| end[axis] - origin[axis]);
        let length = delta.iter().map(|v| v * v).sum::<f32>().sqrt();
        if let Some(firing) = &mut self.firing && length > 0.001 {
            firing.direction = Some(delta.map(|v| v / length));
        }
    }

    /// The v1 Spiderbot's face jump on `target` (the owner's ID of the soldier): the owner's frames now, the
    /// other views through `shown`.
    pub fn spiderbot_attack(&mut self, build: &Build, target: Id, victim: usize, ids: &mut IdTable, now: u64) -> Vec<u8> {
        let Some(deployment) = self.deployment.as_mut().filter(|deployment| deployment.hunter().is_some()) else { return Vec::new() };
        deployment.attack(victim, now);
        let delay = deployment.refill_delay(self.refill);
        if let Some((_, at)) = self.deployment_refill.as_mut().filter(|_| !deployment.cooldown_started()) { *at = deployment.refill_at(delay); }
        let deployment = *deployment;
        self.bot_route.path.clear();
        self.shown.push(Shown::DeploymentJump(deployment, target));
        deployment.face_jump(build, target, ids)
    }

    pub fn ride_deployment(&mut self, head: [f32; 3]) {
        if let Some(deployment) = self.deployment.as_mut() { deployment.ride(head); }
    }

    pub fn take_area_shot(&mut self) -> Option<content::AreaWeapon> { self.area_shot.take() }

    /// The running ultimate's teleport, while it lasts.
    pub fn teleport(&self, now: u64) -> Option<content::Teleport> {
        self.equipped.filter(|skill| !skill.expired(now))?.teleport()
    }

    pub fn take_flame(&mut self, now: u64) -> Option<(content::Flame, [f32; 3])> {
        let skill = self.equipped.filter(|skill| !skill.expired(now))?;
        let flame = skill.flame()?;
        let firing = self.firing.as_mut().filter(|f| f.authorized_until.is_some_and(|until| now < until) && now >= f.next_tick)?;
        let direction = firing.direction?;
        firing.next_tick = now + flame.tick_ms;
        Some((flame, direction))
    }

    /// The native detonator action only sets off charges accepted from this inventory.
    pub fn detonate_c4(&mut self, build: &Build, inventory: &mut Inventory, ids: &mut IdTable, now: u64) -> Vec<u8> {
        let mut frames = Vec::new();
        let Some(content::GrenadeEffect::C4(c4)) = self.grenades.iter().find(|active| active.grenade.waiting_c4()).map(|active| active.grenade.effect) else { return frames; };
        let activation = inventory.instance();
        frames.extend(events::announce(build, ids, &[c4.activation_script, activation]));
        frames.extend(skills::start(build, LOCAL_PLAYER, c4.activation_script, activation, ids));
        frames.extend(self.trigger_c4(build, ids, now));
        frames
    }

    fn trigger_c4(&mut self, build: &Build, ids: &IdTable, now: u64) -> Vec<u8> {
        let mut frames = Vec::new();
        for active in self.grenades.iter_mut().filter(|active| active.grenade.waiting_c4()) {
            let content::GrenadeEffect::C4(c4) = active.grenade.effect else { unreachable!() };
            // The throw's first predicted object is its trajectory graph instance.
            frames.extend(events::wait_for_source(build, LOCAL_PLAYER, active.request.object_ids[0], c4.trigger_node, ids));
            frames.extend(set_off_c4(build, &mut active.grenade, active.impact, &mut self.shown, ids, now));
        }
        frames
    }

    /// Whether a charge of this player waits on the ground or in flight for its trigger.
    pub fn has_waiting_c4(&self) -> bool {
        self.grenades.iter().any(|active| active.grenade.waiting_c4())
    }

    pub fn take_detonated(&mut self) -> Vec<Grenade> { std::mem::take(&mut self.detonated) }

    /// Mines on the ground that react to hostile soldiers: impact instance, position and trigger radius.
    pub fn armed_mines(&self, now: u64) -> Vec<(Id, [f32; 3], f32)> {
        self.grenades.iter().filter_map(|active| {
            let mine = active.grenade.armed_mine(now)?;
            Some((active.impact?, active.grenade.position(), mine.trigger_radius))
        }).collect()
    }

    /// The graphs of a dead owner's mines wait for the server before they remove them.
    pub fn clear_mines(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames = Vec::new();
        while let Some(index) = self.grenades.iter().position(|active| active.grenade.waiting_mine() || active.grenade.waiting_c4()) {
            if let Some(instance) = self.grenades[index].impact {
                let grenade = self.grenades[index].grenade;
                frames.extend(grenade.mine_message(MineEvent::OwnerDied, LOCAL_PLAYER, instance, ids, build));
                self.shown.push(Shown::Mine { grenade, instance, event: MineEvent::OwnerDied });
            }
            frames.extend(self.remove_grenade(build, index, ids));
        }
        frames
    }

    /// The living owner's equipment is replaced (a respawn without a death, an immediate loadout change): its placed
    /// mines and charges go. A mine's graph removes itself only after its owner's death, so the server stops it.
    pub fn discard_placed(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut frames = Vec::new();
        while let Some(index) = self.grenades.iter().position(|active| active.grenade.waiting_mine() || active.grenade.waiting_c4()) {
            if let Some(instance) = self.grenades[index].impact.filter(|_| self.grenades[index].grenade.waiting_mine()) {
                frames.extend(skills::stop(build, LOCAL_PLAYER, instance, ids));
            }
            frames.extend(self.remove_grenade(build, index, ids));
        }
        frames
    }

    /// Disarms and removes one placed mine or C4 charge (e.g. from EMP or Lockout) without exploding it.
    pub fn disarm_placed(&mut self, build: &Build, instance: Id, ids: &IdTable) -> Vec<u8> {
        let Some(index) = self.grenades.iter().position(|active| active.impact == Some(instance)
            && (active.grenade.waiting_mine() || active.grenade.waiting_c4())) else { return Vec::new() };
        let mut frames = if self.grenades[index].grenade.waiting_mine() {
            skills::stop(build, LOCAL_PLAYER, instance, ids)
        } else { Vec::new() };
        frames.extend(self.remove_grenade(build, index, ids));
        frames
    }

    fn remove_grenade(&mut self, build: &Build, index: usize, ids: &IdTable) -> Vec<u8> {
        let active = self.grenades.remove(index);
        let Some(instance) = active.impact else { return Vec::new() };
        self.shown.push(Shown::GrenadeRemoved { instance });
        let mut frames = active.object.map_or_else(Vec::new, |object| crate::game::object_state::remove_skill_object(build, object.object, ids));
        if matches!(active.grenade.effect, content::GrenadeEffect::C4(_)) {
            frames.extend(skills::stop(build, LOCAL_PLAYER, instance, ids));
        }
        frames
    }

    pub fn trigger_mine(&mut self, build: &Build, instance: Id, ids: &IdTable, now: u64) -> Vec<u8> {
        let active = self.grenades.iter_mut().find(|active| active.impact == Some(instance)).expect("an armed mine");
        active.grenade.trigger(now);
        self.shown.push(Shown::Mine { grenade: active.grenade, instance, event: MineEvent::Triggered });
        active.grenade.mine_message(MineEvent::Triggered, LOCAL_PLAYER, instance, ids, build)
    }

    /// Mines on the ground, armed or not, by impact instance and position.
    pub fn placed_mines(&self) -> Vec<(Id, [f32; 3])> {
        self.grenades.iter().filter(|active| active.grenade.waiting_mine())
            .filter_map(|active| Some((active.impact?, active.grenade.position()))).collect()
    }

    /// Charges on the ground that wait for their owner's trigger, by impact instance and position.
    pub fn placed_c4(&self) -> Vec<(Id, [f32; 3])> {
        self.grenades.iter().filter(|active| active.grenade.waiting_c4())
            .filter_map(|active| Some((active.impact?, active.grenade.position()))).collect()
    }

    /// A hostile shot destroyed one placed charge. The graph's damage listener explodes only that charge, as the
    /// shooter's (`ShotDestroy` selects the attacker as `ExplosionOwner`); the owner's `HasDetonated` stays unset,
    /// so their other charges stay down. Every view gets the networked `ManualDetonation` and the explosion gate.
    pub fn shoot_c4(&mut self, build: &Build, instance: Id, by: usize, ids: &IdTable, now: u64) -> Vec<u8> {
        let Some(active) = self.grenades.iter_mut().find(|active| active.impact == Some(instance) && active.grenade.waiting_c4())
            else { return Vec::new() };
        active.grenade.shot_by = Some(by);
        set_off_c4(build, &mut active.grenade, Some(instance), &mut self.shown, ids, now)
    }

    /// A hostile shot destroyed a placed mine: it goes off as its trigger sets it off, as `by`'s.
    pub fn shoot_mine(&mut self, build: &Build, instance: Id, by: usize, ids: &IdTable, now: u64) -> Vec<u8> {
        let active = self.grenades.iter_mut().find(|active| active.impact == Some(instance)).expect("a placed mine");
        active.grenade.shoot(by, now);
        self.shown.push(Shown::Mine { grenade: active.grenade, instance, event: MineEvent::Triggered });
        active.grenade.mine_message(MineEvent::Triggered, LOCAL_PLAYER, instance, ids, build)
    }

    /// The owner's client completed the pickup interaction of a placed mine at `position`. Its graph has added the
    /// mine back and waits for the server; the server returns the ammunition, answers that wait and the removal
    /// wait, and sets `PickedUp`, which leads the other views to the same removal. None refuses the report.
    pub fn pick_up_mine(&mut self, build: &Build, inventory: &mut Inventory, interaction: &skills::Interaction,
        position: [f32; 3], ids: &IdTable) -> Option<Vec<u8>> {
        if interaction.state != skills::Interaction::INTERACTED || interaction.agent != LOCAL_PLAYER { return None; }
        let index = self.grenades.iter().position(|active| active.impact == Some(interaction.instance))?;
        let grenade = self.grenades[index].grenade;
        let content::GrenadeEffect::Mine(mine) = grenade.effect else { return None };
        if mine.pickup.interaction_node != interaction.node || !grenade.waiting_mine()
            || skills::ballistic::distance(grenade.position(), position) > mine.pickup.range { return None; }
        let mut frames = inventory.return_gadget(build, LOCAL_PLAYER, grenade.weapon(), ids)?;
        frames.extend(crate::game::events::wait_for_source(build, LOCAL_PLAYER, interaction.instance, mine.pickup.ammo_node, ids));
        frames.extend(grenade.mine_message(MineEvent::PickedUp, LOCAL_PLAYER, interaction.instance, ids, build));
        self.shown.push(Shown::Mine { grenade, instance: interaction.instance, event: MineEvent::PickedUp });
        frames.extend(self.remove_grenade(build, index, ids));
        Some(frames)
    }

    pub fn take_emp_pulses(&mut self) -> Vec<Grenade> { std::mem::take(&mut self.emp_pulses) }

    pub fn take_flashes(&mut self) -> Vec<(Grenade, Id)> { std::mem::take(&mut self.flashes) }

    /// The smoke clouds that have not cleared yet.
    pub fn smoke_clouds(&mut self, now: u64) -> Vec<([f32; 3], Id, content::Smoke)> {
        self.smoke_clouds.retain(|&(_, until)| now < until);
        self.smoke_clouds.iter().filter_map(|(grenade, _)| match grenade.effect {
            content::GrenadeEffect::Smoke(smoke) => Some((grenade.position(), grenade.weapon(), smoke)), _ => None }).collect()
    }

    pub fn take_firebombs(&mut self, now: u64) -> Vec<(Grenade, bool)> {
        self.grenades.iter_mut().filter_map(|active| {
            let fire = active.grenade.firebomb?;
            if active.impact.is_none() || now >= active.grenade.explode_at || now < active.next_fire { return None; }
            let blast = active.next_fire == 0;
            active.next_fire = now + fire.tick_ms;
            Some((active.grenade, blast))
        }).collect()
    }

    pub fn on_graph_outputs(&mut self, outputs: &skills::NodeOutputs) {
        if let Some(deployment) = self.deployment.as_mut() { deployment.report_hit(outputs); }
    }

    pub fn fly_deployment(&mut self, build: &Build, now: u64, collision: Option<&crate::game::collision::Collision>, ids: &IdTable)
        -> (Vec<u8>, Option<(Deployment, Option<[f32; 3]>, bool)>) {
        let Some(deployment) = self.deployment.as_mut() else { return (Vec::new(), None); };
        let Some((plan, patch, finished)) = deployment.fly(now, collision) else { return (Vec::new(), None); };
        if finished {
            let delay = deployment.refill_delay(self.refill);
            if let Some((_, at)) = self.deployment_refill.as_mut().filter(|_| !deployment.cooldown_started()) { *at = deployment.refill_at(delay); }
        }
        if let Some(at) = patch { self.shown.push(Shown::DeploymentFire(*deployment, at)); }
        self.shown.push(Shown::DeploymentMoved(*deployment, plan.clone()));
        let frames = if self.pending_view.is_some() { Vec::new() } else { plan.encode(build, ids, crate::game::npc::MotionPlan::MIN_ELAPSED_MS) };
        (frames, Some((*deployment, patch, finished)))
    }

    pub fn fly_turret(&mut self, build: &Build, now: u64, collision: Option<&crate::game::collision::Collision>, ids: &IdTable) -> Vec<u8> {
        let Some(deployment) = self.deployment.as_mut() else { return Vec::new(); };
        let flying = !deployment.hovering();
        let plan = deployment.fly_turret(now, collision);
        let mut frames = Vec::new();
        if flying && deployment.hovering() {
            frames.extend(deployment.turret_metadata(build, ids));
            self.shown.push(Shown::DeploymentHovers(*deployment));
        }
        let Some(plan) = plan else { return frames; };
        self.shown.push(Shown::DeploymentMoved(*deployment, plan.clone()));
        frames.extend(plan.encode(build, ids, crate::game::npc::MotionPlan::MIN_ELAPSED_MS));
        frames
    }

    pub fn clear_legion_prey(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(deployment) = self.deployment.as_mut() else { return Vec::new(); };
        if !deployment.clear_prey() { return Vec::new(); }
        self.shown.push(Shown::LegionDetected(*deployment));
        deployment.legion_detected_state(build, false, ids)
    }

    pub fn fly_legion(&mut self, build: &Build, target: usize, goal: [f32; 3], now: u64, collision: Option<&crate::game::collision::Collision>, ids: &IdTable) -> Vec<u8> {
        let Some(deployment) = self.deployment.as_mut() else { return Vec::new(); };
        let hunting = deployment.prey().is_some();
        let plan = deployment.fly_legion(target, goal, now, collision);
        let mut frames = Vec::new();
        if !hunting && deployment.prey().is_some() {
            frames.extend(deployment.legion_detected(build, ids));
            self.shown.push(Shown::LegionDetected(*deployment));
        }
        let Some(plan) = plan else { return frames; };
        self.shown.push(Shown::DeploymentMoved(*deployment, plan.clone()));
        frames.extend(plan.encode(build, ids, crate::game::npc::MotionPlan::MIN_ELAPSED_MS));
        frames
    }

    pub fn detonate_legion(&mut self, build: &Build, inventory: &mut Inventory, ids: &mut IdTable, now: u64) -> Vec<u8> {
        let Some(deployment) = self.deployment else { return Vec::new(); };
        let Some(config) = deployment.legion(now) else { return Vec::new(); };
        let graph = inventory.instance();
        let mut frames = events::announce(build, ids, &[config.detonate_script, graph]);
        // Init pin 202 (`TargetPosition`) places the explosion VFX; without it they spawn at the world origin.
        frames.extend(skills::start_at(build, deployment.entity, config.detonate_script, graph, deployment.position(), ids));
        self.shown.push(Shown::LegionDetonated(deployment, config.detonate_script));
        self.damage_deployment(f32::MAX, now);
        frames
    }

    pub fn stop_ultimate(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.firing = None;
        self.fire_credit = None;
        let skill = self.equipped.take();
        let refill = self.ultra_refill.take();
        let mut frames = self.remove_object(build, ids);
        if let Some(field) = self.field.filter(|field| !field.deployed()) {
            self.field = None;
            frames.extend(field.stop(LOCAL_PLAYER, ids, build));
            self.shown.push(Shown::FieldStopped { instance: field.instance });
        }
        self.log_shield_end("use-stopped", None, None, self.last_clock.0);
        if let Some(mut shield) = self.flash_shield.take() {
            frames.extend(skills::flash_shield::local_teardown(&mut shield, ids, build));
            self.shown.push(Shown::FieldStopped { instance: shield.instance });
            self.ultimate_charge = 0;
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
        }
        if let Some(skill) = skill {
            self.ultimate_charge = self.ultimate_charge.max(skill.unspent_charge());
            frames.extend(self.remove_skill_object(skill, build, ids));
            frames.extend(self.stop_skill(skill, build, ids));
        }
        if let Some(charge) = skill.filter(|skill| skill.ability_cooldown().is_none()).map(EquippedSkill::charge).or(refill.map(|refill| refill.charge)) {
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER,
                if self.refill.is_some() || build.ultimate_charge.is_none() { charge } else { self.ultimate_charge }, ids));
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
        if self.ability_field.is_some_and(|field| cooldowns.iter().any(|cooldown| cooldown.script == field.equip_script())) {
            let field = self.ability_field.as_mut().expect("matched field");
            if let Some(pulse) = field.finish_shock_punch() {
                self.pending_shock_punch = Some((field.instance, field.item_type(), pulse));
            }
            frames.extend(self.end_ability_field(build, inventory, ids, now));
        }
        let unreported = cooldowns.iter().find(|cooldown| cooldown.seconds == 0.);
        if let (Some(cooldown), Some((_, at))) = (unreported, self.deployment_refill)
            && let Some((_, Mechanic::ThrownScript(thrown))) = granted_item(build, inventory)
            && cooldown.script == thrown.equip_script && at > now {
            frames.extend(events::announce(build, ids, &[cooldown.script]));
            let sequence = inventory.sequence();
            frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, sequence, cooldown.script, (at - now) as f32 / 1000., ids).unwrap_or_default());
        }
        for cooldown in cooldowns.iter().filter(|cooldown| self.shock_wire.is_cooldown_script(cooldown.script)) {
            let remaining = self.shock_wire.cooldown_remaining_ms(now) as f32 / 1000.;
            if (cooldown.seconds - remaining).abs() > 0.05 {
                frames.extend(events::announce(build, ids, &[cooldown.script]));
                frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), cooldown.script, remaining, ids).unwrap_or_default());
            }
        }
        frames
    }

    pub fn end_ability_field(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        let Some(field) = self.ability_field.take() else { return Vec::new(); };
        let (item, _) = inventory.ability().expect("an ability field belongs to the granted ability");
        let cooldown = field.cooldown_ms().expect("an ability field has a cooldown");
        let cooldown = self.refill.map_or(cooldown, |refill| refill.ability_ms);
        self.deployment_refill = Some((item, now + cooldown));
        let mut frames = self.stop_ability_field(field, build, ids);
        // Stopping the graph also stops its own StartCooldown node.
        frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), field.equip_script(), cooldown as f32 / 1000., ids).unwrap_or_default());
        frames
    }

    /// Hostile fire on the ultimate field's object: every client gets its health, and the ultimate ends
    /// when it breaks. None when the field has no object with health; the flag tells a destruction.
    pub fn damage_field_object(&mut self, build: &Build, inventory: &Inventory, ids: &IdTable, amount: f32, now: u64) -> Option<(Vec<u8>, bool)> {
        let mut field = self.field?;
        let object = field.object()?;
        let health = field.damage_object(amount)?;
        self.field = Some(field);
        let mut frames = crate::game::object_state::skill_object_health(build, object.object, health, ids);
        self.shown.push(Shown::FieldObjectHealth { instance: field.instance, health });
        let destroyed = health <= 0.;
        if destroyed { frames.extend(self.end_field(field, build, inventory, ids, now)); }
        Some((frames, destroyed))
    }

    /// Hostile fire on the active ultimate's object (the Aegis dome). A destroyed object ends the ultimate as its
    /// expiry does: the client returns to its weapon and the object goes after the break effect.
    pub fn damage_skill_object(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, amount: f32, now: u64) -> Option<(Vec<u8>, bool)> {
        let skill = self.equipped.as_mut()?;
        let object = skill.object()?;
        let health = skill.damage_object(amount)?;
        let instance = skill.instance;
        let mut frames = crate::game::object_state::skill_object_health(build, object, health, ids);
        self.shown.push(Shown::SkillObjectHealth { instance, health });
        let destroyed = health <= 0.;
        if destroyed { frames.extend(self.finish_ultimate(build, ids, now, false, inventory.sequence())); }
        Some((frames, destroyed))
    }

    /// Ends the running ultimate field: the charge is already spent, and a refill starts its recharge.
    fn end_field(&mut self, field: Field, build: &Build, inventory: &Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        self.field = None;
        let mut frames = field.stop(LOCAL_PLAYER, ids, build);
        self.shown.push(Shown::FieldStopped { instance: field.instance });
        if let (Some(refill), Some(charge), Some([(item, item_type), _])) =
            (self.refill, field.charge(), inventory.skill_items()) && item_type == field.item_type() {
            self.ultra_refill = Some(UltraRefill { item, charge, at: now + refill.ultimate_ms });
        }
        frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, self.ultimate_charge, ids));
        frames
    }

    fn end_flash_shield(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: Option<u64>) -> Vec<u8> {
        let Some(mut shield) = self.flash_shield.take() else { return Vec::new() };
        let mut frames = skills::flash_shield::local_teardown(&mut shield, ids, build);
        frames.extend(inventory.holster_sidearm(build, LOCAL_PLAYER, ids));
        self.shown.push(Shown::FieldStopped { instance: shield.instance });
        self.ultimate_charge = 0;
        if let (Some(now), Some(refill), Some([(item, item_type), _])) = (now, self.refill, inventory.skill_items())
            && item_type == shield.item
        {
            self.ultra_refill = Some(UltraRefill { item, charge: shield.config.charge, at: now + refill.ultimate_ms });
        }
        frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
        frames
    }

    pub fn stop_flash_shield(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        self.log_shield_end("stopped", None, Some(inventory), now);
        self.end_flash_shield(build, inventory, ids, Some(now))
    }

    /// A disruption stops what this player has running, as the native status does, but every use
    /// still goes on cooldown or spends its charge. Devices are separate entities and stay. An EMP never
    /// ends a running ultimate (it can only damage one with health); Lockout does.
    pub fn disrupt(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64, ends_ultimates: bool) -> Vec<u8> {
        let mut frames = Vec::new();
        if ends_ultimates {
            if let Some(field) = self.field { frames.extend(self.end_field(field, build, inventory, ids, now)); }
            self.log_shield_end("disrupted", None, Some(inventory), now);
            if self.flash_shield.is_some() { frames.extend(self.end_flash_shield(build, inventory, ids, Some(now))); }
        }
        if self.equipped.is_some_and(|skill| ends_ultimates || skill.ability_cooldown().is_some()) {
            frames.extend(self.finish_ultimate(build, ids, now, true, inventory.sequence()));
        }
        if self.ability_field.is_some() { frames.extend(self.end_ability_field(build, inventory, ids, now)); }
        frames.extend(self.end_status(build, ids, now));
        for active in self.grenades.iter_mut().filter(|active| active.grenade.pulse.is_some() || active.grenade.area_heal.is_some()) {
            active.grenade.explode_at = active.grenade.explode_at.min(now);
        }
        frames
    }

    /// New abilities and ultimates are refused until `until`, while a disruption lasts.
    pub fn lock_until(&mut self, until: u64) {
        self.locked_until = until;
    }

    pub(super) fn locked(&self, now: u64) -> bool {
        now < self.locked_until
    }

    pub fn clear_lock(&mut self) {
        self.locked_until = 0;
    }

    /// Takes the ability away for a round whose rules disable skills, or gives it back; the ultra stays. As in
    /// `scr_pvp_gm_020`, the client's ability usage modifier holds the ability at no charge, without a cooldown.
    pub fn allow_ability(&mut self, build: &Build, inventory: &mut Inventory, allowed: bool, ids: &mut IdTable) -> Vec<u8> {
        if allowed == !self.withheld { return Vec::new(); }
        self.withheld = !allowed;
        let mut frames = self.reset_cooldowns(build, inventory, ids);
        if allowed {
            // The next tick refills it.
            self.deployment_refill = inventory.ability().map(|(item, _)| (item, 0));
            frames.extend(events::ability_usage(build, LOCAL_PLAYER, false, ids));
        } else {
            frames.extend(self.withhold_ability(build, inventory, ids));
        }
        frames
    }

    /// Re-syncs the ability's cooldown/ammo state after a respawn so a device destroyed while the owner was dead
    /// never leaves the ability permanently disabled on the client.
    pub fn sync_ability_on_respawn(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        let Some((item, _)) = inventory.ability() else { return Vec::new() };
        if self.withheld { return Vec::new(); }
        let Some((refill_item, at)) = self.deployment_refill.filter(|&(refill_item, at)| refill_item == item && at != u64::MAX) else {
            return Vec::new();
        };
        let mut frames = Vec::new();
        if at > now {
            frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(refill_item, Ammo { clip: 0, reserve: 0 })], ids));
            if self.deployment.is_none()
                && let Some((_, mechanic)) = granted_item(build, inventory)
                && let Some(script) = mechanic.equip_script()
            {
                frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script,
                    (at - now) as f32 / 1000., ids).unwrap_or_default());
            }
        } else {
            inventory.refill_ability_weapon();
            let ammo = inventory.weapon(refill_item).map_or(Ammo { clip: 1, reserve: 0 }, |(ammo, _)| ammo);
            frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(refill_item, ammo)], ids));
            self.deployment_refill = None;
        }
        frames
    }

    /// Locks the granted ability while the round withholds abilities.
    pub(super) fn withhold_ability(&mut self, build: &Build, inventory: &Inventory, ids: &IdTable) -> Vec<u8> {
        let Some((item, _)) = inventory.ability().filter(|_| self.withheld) else { return Vec::new() };
        self.deployment_refill = Some((item, u64::MAX));
        self.hijack_ready_at = u64::MAX;
        events::ability_usage(build, LOCAL_PLAYER, true, ids)
    }

    /// Clears ability/gadget cooldown locks (e.g., on admin `refill`) and pushes ready snapshots.
    pub fn reset_cooldowns(&mut self, build: &Build, inventory: &mut Inventory, ids: &mut IdTable) -> Vec<u8> {
        self.deployment_refill = None;
        self.ultra_refill = None;
        self.gadget_refill_at = None;
        self.locked_until = 0;
        self.hijack_ready_at = 0;
        self.shock_wire.replenish();
        let mut frames = Vec::new();
        if let Some((item, item_type)) = inventory.ability() {
            if let Some((_, mechanic)) = granted_item(build, inventory) {
                if let Some(script) = mechanic.equip_script() {
                    // The client may not know the script yet (Cleaners' drone before its first use).
                    frames.extend(events::announce(build, ids, &[script]));
                    frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script, 0., ids).unwrap_or_default());
                }
            }
            if build.projectile_weapons.get(&item_type).is_none_or(|p| p.cooldown_ms.is_none()) {
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 1, reserve: 0 })], ids));
            }
        }
        frames
    }

    /// Hijack's cooldown as the client runs it after each answer: the full one after a takeover, the
    /// failed one otherwise. Practice's refill graph removes it after its short delay.
    pub(super) fn hijack_answered(&mut self, hijack: &content::Hijack, taken: bool, now: u64) {
        let cooldown = match self.refill {
            Some(refill) => refill.ability_ms,
            None if taken => hijack.cooldown_ms,
            None => hijack.failed_cooldown_ms,
        };
        self.hijack_ready_at = now + cooldown;
    }

    pub(super) fn hijack_ready(&self, now: u64) -> bool {
        now >= self.hijack_ready_at
    }

    fn stop_ability_field(&mut self, field: Field, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.shown.push(Shown::FieldStopped { instance: field.instance });
        let mut frames = field.stop(LOCAL_PLAYER, ids, build);
        if field.holds_shield() { frames.extend(skills::shield_lowered(build, LOCAL_PLAYER, ids)); }
        frames
    }

    pub fn end_skill_uses(&mut self, build: &Build, ids: &IdTable) -> Vec<u8> {
        self.projectiles.clear();
        self.flash_shield_flashes.clear();
        let mut frames = self.stop_ultimate(build, ids);
        if let Some(field) = self.ability_field.take() {
            frames.extend(self.stop_ability_field(field, build, ids));
        }
        frames.extend(self.end_status(build, ids, 0));
        for active in self.grenades.iter_mut().filter(|active| active.grenade.pulse.is_some()) {
            active.grenade.explode_at = 0;
        }
        if let Some(deployment) = self.deployment.take() {
            frames.extend(deployment.remove(build, LOCAL_PLAYER, ids));
            self.shown.push(Shown::DeploymentRemoved(deployment));
        }
        for (deployment, _) in std::mem::take(&mut self.leaving) { frames.extend(self.take_away(deployment, build, ids)); }
        let (wire_frames, wire_shown) = self.shock_wire.clear(build, ids);
        frames.extend(wire_frames);
        self.shown.extend(wire_shown);
        self.deployment_refill = None;
        frames
    }

    pub(super) fn end_bot_uses(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        let mut frames = self.end_ability_field(build, inventory, ids, now);
        if let Some(field) = self.field {
            frames.extend(self.end_field(field, build, inventory, ids, now));
        }
        let cooldown = self.deployment_refill;
        frames.extend(self.end_skill_uses(build, ids));
        self.deployment_refill = cooldown;
        inventory.clear_sidearm();
        frames
    }

    /// A round transition replaces the whole play area, including uses that outlive a normal death.
    pub(super) fn end_round_uses(&mut self, build: &Build, inventory: &mut Inventory, ids: &IdTable, now: u64) -> Vec<u8> {
        let mut frames = Vec::new();
        if let Some(field) = self.field {
            frames.extend(self.end_field(field, build, inventory, ids, now));
        }
        frames.extend(self.end_skill_uses(build, ids));
        while let Some(active) = self.grenades.pop() {
            if let Some(instance) = active.impact {
                frames.extend(skills::stop(build, LOCAL_PLAYER, instance, ids));
                if let Some(object) = active.object {
                    frames.extend(crate::game::object_state::remove_skill_object(build, object.object, ids));
                }
                self.shown.push(Shown::GrenadeCancelled { instance });
            }
        }
        self.detonated.clear();
        self.emp_pulses.clear();
        self.flashes.clear();
        self.smoke_clouds.clear();
        self.pending_shock_punch = None;
        frames
    }

    /// Bots own no graph runtime to request their persistent objects or confirm a return to their weapon.
    pub(super) fn sync_bot_objects(&mut self, build: &Build, inventory: &mut Inventory, ids: &mut IdTable, now: u64) {
        self.remove_object(build, ids);
        if let Some(skill) = self.equipped.as_mut().filter(|skill| skill.has_object() && skill.object().is_none()) {
            skill.attach(inventory.instance(), LOCAL_PLAYER, ids, build);
            self.shown.push(Shown::SkillObject(*skill));
        }
        for field in [&mut self.field, &mut self.ability_field].into_iter().filter_map(Option::as_mut) {
            if let Some(object) = field.spawn_bot_object(|| inventory.instance(), LOCAL_PLAYER) {
                events::announce(build, ids, &[object.object]);
                self.shown.push(Shown::FieldObject(object));
            }
        }
        for active in &mut self.grenades {
            if let Some(instance) = active.impact && active.object.is_none() && active.grenade.object_kind.is_some() {
                let object = active.grenade.world_object(inventory.instance(), instance);
                events::announce(build, ids, &[object.object]);
                active.object = Some(object);
                self.shown.push(Shown::GrenadeObject(object));
            }
        }
        let wire_shown = self.shock_wire.spawn_bot_objects(build, ids, &mut || inventory.instance(), self.refill, now);
        self.shown.extend(wire_shown);
    }

    pub fn admin_charge(&mut self, build: &Build, inventory: &Inventory, charge: i32, ids: &IdTable) -> anyhow::Result<Vec<u8>> {
        use anyhow::Context;
        let maximum = inventory.skill_items().and_then(|skills| maximum_charge(skills[0].1))
            .context("the granted ultimate has no reconstructed charge")?;
        self.ultimate_charge = charge.clamp(0, maximum);
        self.ultra_refill = None;
        Ok(events::ultimate_snapshot(build, LOCAL_PLAYER, self.ultimate_charge, ids))
    }

    pub fn end_gadget_refill(&mut self) {
        self.gadget_refill_at = None;
    }

    /// The client plays the dome's break effect on its weapon change. After a weapon change the
    /// object goes at once; after expiry it waits for the client's automatic weapon change.
    pub(super) fn finish_ultimate(&mut self, build: &Build, ids: &IdTable, now: u64, weapon_changed: bool, sequence: u32) -> Vec<u8> {
        self.firing = None;
        self.fire_credit = None;
        let skill = self.equipped.take().expect("active ultimate");
        if let Some(cooldown) = skill.ability_cooldown() {
            let cooldown = self.refill.map_or(cooldown, |refill| refill.ability_ms);
            self.deployment_refill = Some((skill.item, now + cooldown));
            // The server ends the graph, so its own cooldown never starts on the client.
            let mut frames = self.stop_skill(skill, build, ids);
            frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, sequence, skill.equip_script(), cooldown as f32 / 1000., ids).unwrap_or_default());
            return frames;
        }
        self.ultimate_charge = skill.unspent_charge();
        self.ultra_refill = self.refill.filter(|_| self.ultimate_charge == 0)
            .map(|refill| UltraRefill { item: skill.item, charge: skill.charge(), at: now + refill.ultimate_ms });
        let mut frames = Vec::new();
        if weapon_changed {
            frames.extend(self.remove_skill_object(skill, build, ids));
        } else {
            self.object_removal = Some((skill, now + OBJECT_REMOVAL_DELAY_MS));
        }
        frames.extend(self.stop_skill(skill, build, ids));
        frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, self.ultimate_charge, ids));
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
        self.last_clock = TransientClock(server_clock);
        let mut field_ready = Vec::new();
        if let Some(skill) = self.equipped.as_mut() && let Some(node) = skill.fire_wait(server_clock) {
            field_ready.extend(events::wait_for_source(build, LOCAL_PLAYER, skill.instance, node, ids));
            self.shown.push(Shown::SkillWait { instance: skill.instance, node });
        }
        for field in [&mut self.field, &mut self.ability_field].into_iter().filter_map(Option::as_mut) {
            if let Some(node) = field.ready(server_clock) {
                field_ready.extend(events::wait_for_source(build, LOCAL_PLAYER, field.instance, node, ids));
                if field.charge().is_some() {
                    self.ultimate_charge = 0;
                    field_ready.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
                }
                self.shown.push(Shown::FieldReady { instance: field.instance, node });
            }
        }
        let wire_ready = self.shock_wire.tick(server_clock, self.refill);
        let mut frames = field_ready;
        if self.object_removal.is_some_and(|(_, at)| server_clock >= at) {
            frames.extend(self.remove_object(build, ids));
        }
        if let Some(field) = self.field.as_mut().filter(|field| !field.deployed() && server_clock >= field.deploy_at()) {
            field.deploy(field.deploy_at());
            self.ultimate_charge = 0;
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, 0, ids));
        }
        if let Some(field) = self.field.filter(|field| field.expired(server_clock)) {
            frames.extend(self.end_field(field, build, inventory, ids, server_clock));
        }
        if self.ability_field.is_some_and(|field| field.expired(server_clock)) {
            frames.extend(self.end_ability_field(build, inventory, ids, server_clock));
        }
        if self.flash_shield.is_some_and(|shield| shield.expired(server_clock)) {
            self.log_shield_end("expired", None, Some(inventory), server_clock);
            frames.extend(self.end_flash_shield(build, inventory, ids, Some(server_clock)));
        } else if let Some(shield) = self.flash_shield.as_mut()
            && let Some(charge) = shield.update(server_clock)
        {
            self.ultimate_charge = charge;
            frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, charge, ids));
        }
        if self.status.is_some_and(|status| server_clock >= status.until) {
            frames.extend(self.end_status(build, ids, server_clock));
        } else if let Some(status) = self.status.as_mut().filter(|status| status.graph.is_none()) {
            frames.extend(status.start_graph(build, LOCAL_PLAYER, inventory.instance(), ids));
        }
        if self.equipped.is_some_and(|skill| skill.expired(server_clock)) {
            frames.extend(self.finish_ultimate(build, ids, server_clock, false, inventory.sequence()));
        } else if let Some(skill) = &mut self.equipped {
            if let Some(detection) = skill.take_detection(server_clock) {
                self.pulses += 1;
                frames.extend(skill.pulse_created(LOCAL_PLAYER, self.pulses, ids, build));
                self.shown.push(Shown::Detected { group: skill.instance, detection, duration_ms: skill.remaining_ms(server_clock), pulse: self.pulses });
            }
            if let Some(charge) = skill.update(server_clock) {
                frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, charge, ids));
            }
        }
        if let Some(refill) = self.ultra_refill.filter(|refill| server_clock >= refill.at) {
            if inventory.skill_items().is_some_and(|skills| skills[0].0 == refill.item) {
                self.ultimate_charge = refill.charge;
                frames.extend(events::ultimate_snapshot(build, LOCAL_PLAYER, refill.charge, ids));
            }
            self.ultra_refill = None;
        }
        while let Some(index) = self.leaving.iter().position(|&(_, at)| server_clock >= at) {
            let (deployment, _) = self.leaving.remove(index);
            frames.extend(self.take_away(deployment, build, ids));
        }
        if let Some(deployment) = &mut self.deployment {
            if deployment.expired(server_clock) {
                frames.extend(deployment.remove(build, LOCAL_PLAYER, ids));
                if let Some(script) = deployment.cooldown_script().filter(|_| !deployment.cooldown_started())
                    && let Some((item, at)) = self.deployment_refill
                    && at > server_clock && inventory.ability().is_some_and(|(instance, _)| instance == item) {
                    frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script,
                        (at - server_clock) as f32 / 1000., ids).unwrap_or_default());
                }
                self.shown.push(Shown::DeploymentRemoved(*deployment));
                self.deployment = None;
            } else {
                if deployment.animations_due(server_clock) {
                    deployment.mark_animated();
                    frames.extend(deployment.animations(build, ids));
                    self.shown.push(Shown::DeploymentAnimated(*deployment));
                }
                let entered = deployment.update(LOCAL_PLAYER, server_clock, clock as i64, build, ids);
                if !entered.is_empty() {
                    self.shown.push(Shown::Deployment(*deployment));
                }
                frames.extend(entered);
            }
        }
        if let Some((item, _)) = self.deployment_refill.filter(|&(_, at)| server_clock >= at) {
            if inventory.ability().is_some_and(|(instance, _)| instance == item) {
                inventory.refill_ability_weapon();
                let ammo = inventory.weapon(item).map_or(Ammo { clip: 1, reserve: 0 }, |(ammo, _)| ammo);
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, ammo)], ids));
            }
            self.deployment_refill = None;
        } else if wire_ready && let Some((item, _)) = inventory.ability() {
            inventory.refill_ability_weapon();
            let ammo = inventory.weapon(item).map_or(Ammo { clip: 1, reserve: 0 }, |(ammo, _)| ammo);
            frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, ammo)], ids));
        }
        self.grenades.retain_mut(|active| {
            let grenade = active.grenade;
            if let Some(instance) = active.impact {
                if let Some(until) = active.cloud_until {
                    if server_clock < until { return true; }
                    if let Some(object) = active.object {
                        frames.extend(crate::game::object_state::remove_skill_object(build, object.object, ids));
                    }
                    self.shown.push(Shown::GrenadeRemoved { instance });
                    return false;
                }
                if server_clock < grenade.explode_at {
                    if let Some((_, Some(node))) = grenade.area_damage() && active.next_poll == 0 {
                        frames.extend(events::wait_for_source_vec3(build, LOCAL_PLAYER, instance, node, grenade.position(), ids));
                        self.shown.push(Shown::GrenadeReady { instance, node, position: grenade.position() });
                        active.next_poll = u64::MAX;
                    }
                    if let Some(pulse) = grenade.pulse.filter(|_| server_clock >= active.next_pulse) {
                        active.next_pulse += pulse.interval_ms;
                        self.pulses += 1;
                        frames.extend(skills::pulse_created(build, LOCAL_PLAYER, instance, pulse.node, self.pulses, ids));
                        self.shown.push(Shown::Pulse { instance, kind: pulse, pulse: self.pulses });
                    }
                    if let content::GrenadeEffect::Mine(mine) = grenade.effect && server_clock >= active.next_poll {
                        active.next_poll = server_clock + mine.poll_ms;
                        frames.extend(grenade.mine_message(MineEvent::Poll, LOCAL_PLAYER, instance, ids, build));
                        self.shown.push(Shown::Mine { grenade, instance, event: MineEvent::Poll });
                    }
                    if let content::GrenadeEffect::C4(c4) = grenade.effect && server_clock >= active.next_poll {
                        active.next_poll = server_clock + c4.poll_ms;
                        frames.extend(events::wait_for_source(build, LOCAL_PLAYER, instance, c4.poll_node, ids));
                        self.shown.push(Shown::C4Poll { instance, node: c4.poll_node });
                    }
                    return true;
                }
                if grenade.pulse.is_some() {
                    if server_clock < grenade.explode_at + PULSE_GRAPH_GRACE_MS { return true; }
                    frames.extend(skills::stop(build, LOCAL_PLAYER, instance, ids));
                }
                if grenade.object_kind.is_some() || grenade.direct_damage().is_some() { detonate(build, &mut self.detonated, &mut self.emp_pulses, &mut self.flashes, &mut self.smoke_clouds, grenade, instance, server_clock); }
                if let Some(until) = smoke_until(build, &grenade, server_clock) {
                    active.cloud_until = Some(until);
                    return true;
                }
                if let Some(object) = active.object {
                    frames.extend(crate::game::object_state::remove_skill_object(build, object.object, ids));
                }
                self.shown.push(Shown::GrenadeRemoved { instance });
                return false;
            }
            if server_clock < grenade.handover_at || grenade.hit_pending() { return true; }
            let instance = inventory.instance();
            frames.extend(events::announce(build, ids, &[grenade.script, grenade.equip, instance]));
            frames.extend(grenade.message(LOCAL_PLAYER, instance, server_clock, ids, build));
            self.shown.push(Shown::Grenade { grenade, instance, server_clock });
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
            if server_clock >= grenade.explode_at {
                if grenade.object_kind.is_some() || grenade.direct_damage().is_some() { detonate(build, &mut self.detonated, &mut self.emp_pulses, &mut self.flashes, &mut self.smoke_clouds, grenade, instance, server_clock); }
                if let Some(until) = smoke_until(build, &grenade, server_clock) {
                    active.cloud_until = Some(until);
                    return true;
                }
                self.shown.push(Shown::GrenadeRemoved { instance });
            }
            server_clock < grenade.explode_at
        });
        if self.gadget_refill_at.is_some_and(|at| server_clock >= at) {
            frames.extend(inventory.replenish_gadget(build, LOCAL_PLAYER, ids));
            self.gadget_refill_at = None;
        }
        frames
    }

    /// A blocked projectile can consume the predicted charge without sending a throw.
    pub fn put_away_ammo(&self, build: &Build, inventory: &Inventory, ids: &IdTable) -> Vec<u8> {
        let Some((_, Mechanic::DeployedNpc(_))) = granted_item(build, inventory) else { return Vec::new() };
        let (item, _) = inventory.ability().expect("granted ability");
        inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: i32::from(self.deployment_refill.is_none()), reserve: 0 })], ids)
    }

    pub fn on_equip(&mut self, build: &Build, item: Id, item_type: Id, inventory: &mut Inventory, ids: &IdTable, now: u64, sequence: u32) -> Vec<u8> {
        let mut frames = self.remove_object(build, ids);
        if self.equipped.is_some_and(|skill| item != skill.item) {
            frames.extend(self.finish_ultimate(build, ids, now, true, sequence));
        }
        if self.flash_shield.is_some_and(|shield| !shield.allows_equip(item_type)) {
            self.log_shield_end("weapon-switched", Some(item_type), Some(inventory), now);
            frames.extend(self.end_flash_shield(build, inventory, ids, Some(now)));
        }
        frames
    }

    /// A thrower's client reports its sticky grenade hitting an entity in flight; the world checks that it names
    /// a soldier near the hit before the grenade attaches (`stuck_grenades`, `stick`).
    pub fn on_impacts(&mut self, impacts: &[crate::game::actions::ImpactRequest]) {
        for impact in impacts.iter().filter(|impact| impact.object != Id::NULL) {
            let Some(active) = self.grenades.iter_mut().rev()
                .find(|active| active.impact.is_none() && !active.impact_reported && active.grenade.stuck.is_none()
                    && (active.grenade.sticks || active.grenade.direct_damage().is_some() && active.request.started_at == impact.started_at
                        && (0..=active.request.end.elapsed_ms).contains(&impact.impact_at.saturating_sub(impact.started_at)))) else { continue };
            active.impact_reported = active.grenade.direct_damage().is_some();
            active.grenade.stuck = Some(skills::Stuck { entity: impact.object, body_part: impact.other,
                position: impact.position, flight_ms: impact.impact_at.saturating_sub(impact.started_at).max(0) as u64, victim: None });
        }
    }

    /// Reported hits the world has yet to accept, by grenade index.
    pub fn pending_hits(&self) -> Vec<(usize, Grenade)> {
        self.grenades.iter().enumerate().filter(|(_, active)| active.grenade.hit_pending()).map(|(index, active)| (index, active.grenade)).collect()
    }

    /// Attaches a grenade to its victim, or lets it land where its client predicted.
    pub fn resolve_hit(&mut self, index: usize, victim: Option<(usize, [f32; 3])>, now: u64) {
        let grenade = &mut self.grenades[index].grenade;
        match victim {
            Some((victim, position)) => grenade.stick(victim, position, now),
            None => grenade.stuck = None,
        }
    }

    /// Accepts each new throw of an owned deployable ability or grenade and confirms it.
    /// `input_clock` is the client's raw batch clock (same domain as `request.input_clock`);
    /// `clock` is the server's monotonic confirmation clock for wire echoes.
    pub fn on_throws_at(&mut self, build: &Build, inventory: &mut Inventory, throws: &[ThrowRequest], ids: &mut IdTable,
        server_clock: u64, clock: u64, input_clock: i64, position: [f32; 3],
        firebomb_position: impl Fn(&ThrowRequest) -> [f32; 3]) -> Vec<u8> {
        let mut frames = Vec::new();
        let mut throws: Vec<_> = throws.iter().collect();
        throws.sort_by_key(|request| request.echo.sequence);
        for request in throws {
            if self.thrown.is_some_and(|newest| request.echo.sequence <= newest) {
                if !self.logged_uses.iter().any(|&(sequence, _)| sequence == request.echo.sequence) {
                    self.log_use(request, "refused-stale-sequence", server_clock);
                }
                continue;
            }
            if request.object_ids.iter().any(|&id| id != Id::NULL && ids.index(id).is_some()) {
                self.log_use(request, "refused-known-object-id", server_clock);
                continue;
            }
            let ability = granted_ability(build, inventory, request);
            if let Some((weapon, Mechanic::DeployedNpc(npc))) = ability {
                if !Deployment::matches(request, &npc) {
                    self.log_use(request, "refused-unexpected-request", server_clock);
                    continue;
                }
                self.thrown = Some(request.echo.sequence);
                if self.deployment_refill.is_some() || self.locked(server_clock) {
                    self.log_use(request, "refused-not-ready", server_clock);
                    // Without an answer the client waits for this throw forever.
                    frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
                    continue;
                }
                let instance = inventory.instance();
                let entity = inventory.instance();
                if npc.incinerator.is_some() { inventory.instance(); }
                let mut wanted = Deployment::resources(&npc).to_vec();
                wanted.extend(Deployment::ids_of(&npc, instance, entity));
                frames.extend(events::announce(build, ids, &wanted));
                // Drones take off from their user, as their graphs spawn them above the player.
                let authoritative = if npc.incinerator.is_some() || npc.flying_turret.is_some() {
                    ThrowRequest { origin: position, end: crate::game::actions::TrajectoryEnd { position, ..request.end }, ..request.clone() }
                } else { request.clone() };
                let deployment = Deployment::accepted(&authoritative, npc, weapon, input_clock, server_clock, instance, entity)
                    .with_hunter(build.spiderbot_hunter);
                let delay = deployment.refill_delay(self.refill);
                self.deployment_refill = Some((request.item, deployment.refill_at(delay)));
                self.pending_view = None;
                if let Some(previous) = self.deployment.replace(deployment) {
                    frames.extend(previous.remove(build, LOCAL_PLAYER, ids));
                    self.shown.push(Shown::DeploymentRemoved(previous));
                }
                self.bot_route = BotRoute::default();
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
                if deployment.starts_cooldown_on_deploy()
                    && let Some(script) = deployment.cooldown_script()
                {
                    frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), script, delay as f32 / 1000., ids).unwrap_or_default());
                }
            } else if let Some((weapon, Mechanic::ShockWire(wire))) = ability {
                if request.fuse_ms != -1 || request.variant != 0 {
                    self.log_use(request, "refused-unexpected-request", server_clock);
                    continue;
                }
                self.thrown = Some(request.echo.sequence);
                if self.locked(server_clock) || self.withheld || !self.shock_wire.begin_deploy(weapon, wire, self.refill, request.end.position, server_clock) {
                    self.log_use(request, "refused-not-ready", server_clock);
                    frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
                    continue;
                }
                let deploy_instance = inventory.instance();
                let child_instance = skills::first_child(deploy_instance);
                self.shock_wire.queue_throw_deploy(weapon, wire, request.end.position, child_instance);
                let cooldown = self.refill.map_or(wire.cooldown_ms, |r| r.ability_ms);
                self.deployment_refill = Some((request.item, server_clock + cooldown));
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
                frames.extend(events::announce(build, ids, &[wire.deploy_script, wire.equip_script, deploy_instance, child_instance]));
                frames.extend(skills::shock_wire::ShockWireState::deploy_start_message(
                    build, LOCAL_PLAYER, wire.deploy_script, wire.equip_script, deploy_instance, weapon,
                    request.counter, request.end.position, request.end.direction, request.end.normal, ids,
                ));
                frames.extend(SkillCooldownAction::start(build, LOCAL_PLAYER, inventory.sequence(), wire.equip_script, cooldown as f32 / 1000., ids).unwrap_or_default());
            } else if let Some((weapon, Mechanic::ThrownScript(thrown))) = ability {
                if !Grenade::matches_ability(request, &thrown) {
                    self.log_use(request, "refused-unexpected-request", server_clock);
                    continue;
                }
                if thrown.direct_damage.is_some() {
                    let norm: f32 = request.direction.iter().map(|v| v * v).sum();
                    if skills::ballistic::distance(request.origin, position) > 4. || !(0.98..=1.02).contains(&norm) {
                        self.log_use(request, "refused-implausible-origin", server_clock);
                        continue;
                    }
                }
                self.thrown = Some(request.echo.sequence);
                if self.deployment_refill.is_some() || self.locked(server_clock) {
                    self.log_use(request, "refused-not-ready", server_clock);
                    frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
                    continue;
                }
                let authoritative = if thrown.firebomb.is_some() {
                    let position = firebomb_position(request);
                    ThrowRequest { origin: position, end: crate::game::actions::TrajectoryEnd { position, ..request.end }, ..request.clone() }
                } else { request.clone() };
                let grenade = Grenade::ability(&authoritative, thrown, weapon, input_clock, server_clock);
                let delay = self.refill.map_or(thrown.cooldown_ms, |refill| refill.ability_ms);
                self.deployment_refill = Some((request.item, if thrown.direct_damage.is_some() { server_clock } else { grenade.explode_at } + delay));
                self.grenades.push(ActiveGrenade { grenade, request: request.clone(), clock, impact: None, impact_reported: false, object: None, next_pulse: 0, next_fire: 0, next_poll: 0, cloud_until: None });
                frames.extend(inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(request.item, Ammo { clip: 0, reserve: 0 })], ids));
            } else if self.grenades.len() < MAX_ACTIVE_GRENADES
                && let Some((weapon, grenade)) = inventory.consume_throw(request)
            {
                let limit = match grenade.effect {
                    content::GrenadeEffect::Mine(mine) => Some(mine.limit),
                    content::GrenadeEffect::C4(c4) => Some(c4.limit),
                    _ => None,
                };
                if let Some(limit) = limit {
                    let placed: Vec<usize> = (0..self.grenades.len()).filter(|&index| self.grenades[index].grenade.effect == grenade.effect
                        && self.grenades[index].grenade.explode_at == u64::MAX).collect();
                    if placed.len() >= limit { frames.extend(self.remove_grenade(build, placed[0], ids)); }
                }
                self.grenades.push(ActiveGrenade { grenade: Grenade::accepted(request, grenade, weapon, input_clock, server_clock),
                    request: request.clone(), clock, impact: None, impact_reported: false, object: None, next_pulse: 0, next_fire: 0, next_poll: 0, cloud_until: None });
                self.gadget_refill_at = self.refill.map(|refill| server_clock + refill.gadget_ms)
                    .or_else(|| self.fabricator.then_some(server_clock + crate::game::talents::FABRICATOR_REFILL_MS));
            } else {
                // Lockout and the drone strike work through their graphs, which report on their own.
                self.log_use(request, if ability.is_some() { "left-to-its-graph" } else { "refused-unknown-item" }, server_clock);
                continue;
            }
            self.log_use(request, "accepted", server_clock);
            frames.extend(events::announce(build, ids, &request.echo.ids()));
            frames.extend(request.confirmation(ids, build, clock));
            self.shown.push(Shown::Thrown { request: request.clone(), clock });
            self.thrown = Some(request.echo.sequence);
        }
        frames
    }

    #[cfg(test)]
    pub fn on_throws(&mut self, build: &Build, inventory: &mut Inventory, throws: &[ThrowRequest], ids: &mut IdTable,
        server_clock: u64, clock: u64, position: [f32; 3]) -> Vec<u8> {
        self.on_throws_at(build, inventory, throws, ids, server_clock, clock, clock as i64, position, |_| position)
    }
}

/// Sets off one charge: it explodes after `C4_TRIGGER_DELAY_MS`, and its graph (owner's and observers') gets
/// `ManualDetonation` and the explosion gate. The quick trigger's listener sets `ManualDetonation` only behind the
/// server's NetContext branch, so the owner needs it too; `ImpulseOnce` keeps the detonator path single.
fn set_off_c4(build: &Build, grenade: &mut Grenade, impact: Option<Id>, shown: &mut Vec<Shown>, ids: &IdTable, now: u64) -> Vec<u8> {
    let content::GrenadeEffect::C4(c4) = grenade.effect else { panic!("only a C4 is set off") };
    grenade.explode_at = now + C4_TRIGGER_DELAY_MS;
    let Some(instance) = impact else { return Vec::new() };
    shown.push(Shown::C4Detonated { instance, variable: c4.trigger_variable, node: c4.explosion_node });
    let mut frames = skills::sync_bool(build, LOCAL_PLAYER, instance, c4.trigger_variable, true, ids);
    frames.extend(events::wait_for_source(build, LOCAL_PLAYER, instance, c4.explosion_node, ids));
    frames
}

/// Files a ground grenade under the pass of the world that resolves its effect.
/// When a smoke grenade detonating now clears.
fn smoke_until(build: &Build, grenade: &Grenade, now: u64) -> Option<u64> {
    matches!(grenade.effect, content::GrenadeEffect::Smoke(_)).then(|| now + build.smoke_clouds[&grenade.weapon()].duration_ms)
}

fn detonate(build: &Build, blasts: &mut Vec<Grenade>, emps: &mut Vec<Grenade>, flashes: &mut Vec<(Grenade, Id)>, smokes: &mut Vec<(Grenade, u64)>, grenade: Grenade, impact: Id, now: u64) {
    match grenade.effect {
        content::GrenadeEffect::Blast | content::GrenadeEffect::Mine(_) | content::GrenadeEffect::C4(_) => blasts.push(grenade),
        content::GrenadeEffect::Emp { .. } => emps.push(grenade),
        content::GrenadeEffect::Flash { .. } => flashes.push((grenade, impact)),
        content::GrenadeEffect::Smoke(_) => smokes.push((grenade, smoke_until(build, &grenade, now).expect("a smoke grenade"))),
    }
}

/// The native resource limit of a reconstructed ultimate.
fn maximum_charge(item: Id) -> Option<i32> {
    match content::get().ability(item)?.mechanic? {
        Mechanic::EquippedTimed(skill) => Some(skill.charge),
        Mechanic::DeployedField(skill) => match skill.effect {
            content::FieldEffect::Damage { charge, .. } => charge,
            content::FieldEffect::Healing { charge, .. } | content::FieldEffect::Lockout { charge, .. } => Some(charge),
            content::FieldEffect::Shield { .. } | content::FieldEffect::Timed { .. } | content::FieldEffect::ShockPunch { .. } => None,
        },
        Mechanic::FlashShield(shield) => Some(shield.charge),
        _ => None,
    }
}

/// The granted ability's item type and mechanic, when its build has verified them.
pub(super) fn granted_item(build: &Build, inventory: &Inventory) -> Option<(Id, Mechanic)> {
    let (_, item_type) = inventory.ability()?;
    if !build.ability_mechanics.contains(&item_type) { return None; }
    let mut mechanic = content::get().ability(item_type)?.mechanic?;
    if let (Mechanic::DeployedNpc(npc), Some(values)) = (&mut mechanic, build.deployed_npcs.get(&item_type)) {
        (npc.cooldown_ms, npc.max_health, npc.base_health) = (values.cooldown_ms, values.max_health, values.base_health);
    }
    if let (Mechanic::DeployedNpc(npc), Some(hunter)) = (&mut mechanic, build.spiderbot_hunter) && npc.spiderbot.is_some() {
        // The v1 deploy graph spawns the bot itself, not in a v2 child graph.
        (npc.npc_template, npc.spawn_in_child, npc.lifetime_ms) = (hunter.npc_template, false, Some(hunter.lifetime_ms));
    }
    Some((item_type, mechanic))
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

    #[test]
    fn shock_punch_pulses_once_after_the_dash_and_starts_its_cooldown() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-shock-punch-skill-start")).unwrap();
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let faction = content::get().faction(15).unwrap();
        let mut inventory = Inventory::default();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        assert!(abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 1000, [0.; 3]).is_some());
        assert!(abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 1001, [0.; 3]).is_none());
        let mut early = abilities.clone();
        let mut early_inventory = inventory.clone();
        let mut early_ids = ids.clone();
        let frame = Message::parse(&fixture!("season3-biovida-cooldown-input")).unwrap();
        let mut cooldown = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().skill_cooldowns.remove(0);
        cooldown.script = request.scripts[1];
        cooldown.seconds = 40.;
        early.on_cooldowns(build, &mut early_inventory, &[cooldown], &mut early_ids, 1200);
        assert!(early.take_shock_punch(1201).is_some(), "an interrupted dash still pulses before its cooldown");
        assert!(early.take_shock_punch(1202).is_none());
        assert_eq!(early.deployment_refill.unwrap().1, 41200);
        assert!(abilities.take_shock_punch(1403).is_none());
        let (_, weapon, pulse) = abilities.take_shock_punch(1404).unwrap();
        assert_eq!(weapon, faction.abilities[0]);
        assert_eq!((pulse.emp.status_ms, pulse.stun_ms, pulse.device_damage), (6000, 750, 10000.));
        assert!(abilities.take_shock_punch(1405).is_none());
        let frames = abilities.tick(build, &mut inventory, &mut ids, 1604, 1604);
        assert!(opcodes(&frames).contains(&build.events.agent_actions));
        assert_eq!(abilities.deployment_refill.unwrap().1, 41604);
        assert!(abilities.take_shock_punch(1605).is_none());
    }

    #[test]
    fn shuriken_accepts_one_owned_throw_and_its_matching_impact() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-shuriken-throw-input")).unwrap();
        let request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let impact_frame = Message::parse(&fixture!("season3-shuriken-impact-input")).unwrap();
        let impact = crate::game::input::decode(build, &impact_frame.body, LOCAL_PLAYER, None).unwrap().impacts.remove(0);
        assert_eq!(request.started_at, impact.started_at);
        let faction = content::get().faction(15).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        let at = request.origin;
        assert!(abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1000, request.input_clock as u64, [0.; 3]).is_empty());
        assert!(!abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1000, request.input_clock as u64, at).is_empty());
        assert_eq!(abilities.deployment_refill.unwrap().1, 41_000);
        assert!(abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1001, request.input_clock as u64, at).is_empty());
        let mut stale = impact.clone();
        stale.started_at -= 1;
        abilities.on_impacts(&[stale]);
        assert!(abilities.pending_hits().is_empty());
        abilities.on_impacts(&[impact.clone(), impact]);
        assert_eq!(abilities.pending_hits().len(), 1);
        abilities.resolve_hit(0, Some((2, at)), 1050);
        abilities.tick(build, &mut inventory, &mut ids, 1050, 1050);
        let hits = abilities.take_detonated();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].direct_damage().unwrap().damage, 100.);
        abilities.tick(build, &mut inventory, &mut ids, 1100, 1100);
        assert!(abilities.take_detonated().is_empty());
    }

    #[test]
    fn stolas_deploys_from_its_captured_e_request() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-stolas-throw-input")).unwrap();
        let request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(2).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        let frames = abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, request.input_clock as u64, request.origin);
        assert!(!frames.is_empty());
        assert!(abilities.deployment.is_some());
        abilities.tick(build, &mut inventory, &mut ids, 0, 0);
        abilities.tick(build, &mut inventory, &mut ids, 1, 1);
        assert!(abilities.deployment.unwrap().linked());
        let at = abilities.deployment.unwrap().position();
        assert!(!abilities.fly_turret(build, 1001, None, &ids).is_empty());
        assert!((skills::ballistic::distance(at, abilities.deployment.unwrap().position()) - 4.).abs() < 0.001);
        abilities.fly_turret(build, 10_000, None, &ids);
        assert!((skills::ballistic::distance(at, abilities.deployment.unwrap().position()) - 25.).abs() < 0.001);
        let mut next_round = abilities.clone();
        let npc = next_round.deployment.unwrap().entity;
        next_round.take_shown();
        let cleanup = next_round.end_round_uses(build, &mut inventory.clone(), &ids, 10_001);
        assert_eq!(opcodes(&cleanup), [build.events.skill_stop, build.events.remove_entity]);
        assert!(matches!(next_round.take_shown().as_slice(), [Shown::DeploymentRemoved(deployment)] if deployment.entity == npc));
        assert!(next_round.deployment.is_none());
        assert!(next_round.end_round_uses(build, &mut inventory.clone(), &ids, 10_002).is_empty());
        abilities.tick(build, &mut inventory, &mut ids, 30_000, 30_000);
        assert!(abilities.deployment.is_none());
        assert_eq!(abilities.deployment_refill.unwrap().1, 65_000);
    }

    #[test]
    fn cherry_bomb_is_accepted_from_its_captured_throw() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-cherry-bomb-throw-input")).unwrap();
        let request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(9).unwrap();
        let cherry = *faction.abilities.iter().find(|item| item.to_guid() == "271647AA62F456620002E18B7C7075F2").unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, cherry, faction.ultimate, &mut ids);
        assert_eq!(inventory.ability().map(|(instance, _)| instance), Some(request.item), "the throw names the granted ability");
        let Some((_, Mechanic::ThrownScript(thrown))) = granted_item(build, &inventory) else { panic!("Cherry Bomb is a thrown script") };
        assert!(Grenade::matches_ability(&request, &thrown), "{:?}", request.end);
        let mut abilities = Abilities::new(None);
        let frames = abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, request.input_clock as u64, request.origin);
        assert!(!frames.is_empty());
        assert_eq!(abilities.grenades.len(), 1);
    }

    #[test]
    fn legion_arms_then_pursues_and_detonates_once_with_a_native_cooldown() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-legion-throw-input")).unwrap();
        let request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(2).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        let Some(Mechanic::DeployedNpc(npc)) = content::get().ability(faction.abilities[1]).unwrap().mechanic else { panic!("Legion NPC"); };
        let instance = inventory.instance();
        let entity = inventory.instance();
        ids.add(&Deployment::resources(&npc));
        ids.add(&Deployment::ids_of(&npc, instance, entity));
        abilities.deployment = Some(Deployment::accepted(&request, npc, faction.abilities[1], request.input_clock, 0, instance, entity));
        abilities.deployment_refill = Some((request.item, u64::MAX));
        abilities.tick(build, &mut inventory, &mut ids, 10_000, 10_000);
        abilities.tick(build, &mut inventory, &mut ids, 10_001, 10_001);
        assert!(abilities.deployment.unwrap().legion(11_250).is_none());
        assert!(abilities.deployment.unwrap().legion(11_251).is_some());
        let from = abilities.deployment.unwrap().position();
        let goal = [from[0] + 10., from[1], from[2]];
        let detected = abilities.deployment.unwrap().with_ids(instance, entity).legion_detected(build, &ids);
        assert!(!detected.is_empty());
        let first = abilities.fly_legion(build, 42, goal, 11_251, None, &ids);
        assert!(first.starts_with(&detected), "lock-on sends the warning metadata");
        assert!(matches!(abilities.shown.as_slice(), [.., Shown::LegionDetected(_)]));
        abilities.fly_legion(build, 42, goal, 11_351, None, &ids);
        assert!(abilities.shown.iter().filter(|shown| matches!(shown, Shown::LegionDetected(_))).count() == 1);
        assert!(abilities.deployment.unwrap().position()[1] > from[1], "it pops up first");
        for now in (11_451..13_000).step_by(100) { abilities.fly_legion(build, 42, goal, now, None, &ids); }
        assert!(abilities.deployment.unwrap().position()[0] > from[0]);
        assert!(!abilities.deployment.unwrap().legion_detonates(18_750, None));
        assert!(abilities.deployment.unwrap().legion_detonates(18_751, None));
        assert!(!abilities.detonate_legion(build, &mut inventory, &mut ids, 18_751).is_empty());
        assert!(abilities.detonate_legion(build, &mut inventory, &mut ids, 18_751).is_empty());
        assert_eq!(abilities.deployment_refill.unwrap().1, 48_751);
    }

    #[test]
    fn holding_the_ability_button_recalls_legion_with_the_cooldown_its_hunt_earned() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-legion-throw-input")).unwrap();
        let request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(2).unwrap();
        for (hunts, cooldown) in [(false, 10_000), (true, 30_000)] {
            let mut inventory = Inventory::starting_at(request.item.low);
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut ids);
            let mut abilities = Abilities::new(None);
            abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, request.input_clock as u64, request.origin);
            abilities.tick(build, &mut inventory, &mut ids, 10_000, 10_000);
            abilities.tick(build, &mut inventory, &mut ids, 10_001, 10_001);
            let device = abilities.deployment.unwrap();
            if hunts {
                let at = device.position();
                for now in (11_251..12_000).step_by(100) { abilities.fly_legion(build, 42, [at[0] + 10., at[1], at[2]], now, None, &ids); }
            }
            let captured = Message::parse(&fixture!("season3-legion-recall")).unwrap();
            assert_eq!(captured.opcode, build.events.skill_cancelled.unwrap());
            let recall = skills::NodeFinished { instance: device.instance, ..skills::NodeFinished::parse_cancel(&captured.body, LOCAL_PLAYER).unwrap() };
            assert_eq!(recall.node, 32133);
            assert!(abilities.recall_deployment(build, &mut inventory, skills::NodeFinished { node: 1, ..recall }, &mut ids, 12_000).is_none());
            assert!(!abilities.recall_deployment(build, &mut inventory, recall, &mut ids, 12_000).unwrap().is_empty());
            assert!(abilities.deployment.is_none());
            assert_eq!(abilities.deployment_refill.unwrap().1, 12_000 + cooldown);
            // Everyone sees it break apart before it is gone.
            assert!(matches!(abilities.shown.last(), Some(Shown::DeploymentBroken(_))));
            abilities.tick(build, &mut inventory, &mut ids, 12_000 + device.break_ms() - 1, 0);
            assert!(matches!(abilities.shown.last(), Some(Shown::DeploymentBroken(_))));
            abilities.tick(build, &mut inventory, &mut ids, 12_000 + device.break_ms(), 0);
            assert!(matches!(abilities.shown.last(), Some(Shown::DeploymentRemoved(_))));
            assert!(abilities.recall_deployment(build, &mut inventory, recall, &mut ids, 12_001).is_none());
            abilities.tick(build, &mut inventory, &mut ids, 12_000 + cooldown, 12_000);
            assert!(abilities.ability_ready(build, &inventory, 12_000 + cooldown).is_some());
        }
    }

    #[test]
    fn a_recalled_turret_or_el_remedio_makes_room_for_the_next_one() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let captured = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        for (name, item, node, cooldown) in [("Scrap Turret", "657B1595593EA9AC000034C46FE37752", 25336, 40_000),
            ("El Remedio", "2736EF8C5E3874D00004E7BEEE0A72DB", 27233, 30_000)] {
            let mut request = captured.clone();
            if name == "El Remedio" { request.object_ids[0] = Id::NULL; }
            let mut inventory = Inventory::starting_at(request.item.low);
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            inventory.grant_skills(build, LOCAL_PLAYER, Id::from_guid(item).unwrap(), content::get().faction(5).unwrap().ultimate, &mut ids);
            let mut abilities = Abilities::new(None);
            let mut throw = |abilities: &mut Abilities, inventory: &mut Inventory, ids: &mut IdTable, now: u64| {
                let frames = abilities.on_throws(build, inventory, std::slice::from_ref(&request), ids, now, request.input_clock as u64, request.origin);
                request.echo.sequence += 1;
                for id in request.object_ids.iter_mut().filter(|id| **id != Id::NULL) { id.low += 1; }
                (abilities.take_uses()[0].outcome, frames)
            };
            assert_eq!(throw(&mut abilities, &mut inventory, &mut ids, 0).0, "accepted", "{name}");
            abilities.tick(build, &mut inventory, &mut ids, 10_000, 0);
            abilities.tick(build, &mut inventory, &mut ids, 10_001, 0);
            let (outcome, answer) = throw(&mut abilities, &mut inventory, &mut ids, 11_000);
            assert_eq!(outcome, "refused-not-ready");
            assert!(!answer.is_empty(), "the client hears about a refused throw");
            let recall = skills::NodeFinished { instance: abilities.deployment.unwrap().instance, node };
            assert!(!abilities.recall_deployment(build, &mut inventory, recall, &mut ids, 12_000).unwrap().is_empty());
            assert!(abilities.deployment.is_none());
            assert_eq!(abilities.deployment_refill.unwrap().1, 12_000 + cooldown);
            abilities.tick(build, &mut inventory, &mut ids, 12_000 + cooldown, 0);
            assert_eq!(throw(&mut abilities, &mut inventory, &mut ids, 12_001 + cooldown).0, "accepted");
        }
    }

    #[test]
    fn a_hijack_starts_the_owners_cooldown_once() {
        use crate::game::team::Team::{Alpha, Bravo};
        let build = season3();
        let frame = Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(5).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, request.input_clock as u64, request.origin);
        abilities.tick(build, &mut inventory, &mut ids, 10_000, 0);
        abilities.tick(build, &mut inventory, &mut ids, 10_001, 0);
        let (_, cooldown) = abilities.take_over_deployment(2, Some(Bravo), 20_000);
        let (_, delay) = cooldown.expect("the first hijack starts the cooldown");
        assert_eq!(abilities.deployment_refill.unwrap().1, 20_000 + delay);
        // A teammate takes it back and it is damaged: the owner's cooldown keeps running.
        assert!(abilities.take_over_deployment(3, Some(Alpha), 30_000).1.is_none());
        abilities.damage_deployment(1., 31_000);
        assert_eq!(abilities.deployment_refill.unwrap().1, 20_000 + delay);
        // Ready again while the taken turret still stands; a new one replaces it.
        abilities.tick(build, &mut inventory, &mut ids, 20_000 + delay, 0);
        assert!(abilities.deployment_refill.is_none() && abilities.deployment.is_some());
        request.echo.sequence += 1;
        request.object_ids[0].low += 1; request.object_ids[1].low += 1;
        assert!(!abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 21_000 + delay,
            request.input_clock as u64, request.origin).is_empty());
        assert!(abilities.deployment.unwrap().taken_by().is_none());
    }

    #[test]
    fn every_throw_is_logged_once_with_what_became_of_it() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(5).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        assert_eq!(abilities.readiness(&inventory).refill_at, None);
        let mut throw = |request: &ThrowRequest, now: u64| {
            abilities.on_throws(build, &mut inventory, std::slice::from_ref(request), &mut ids, now, request.input_clock as u64, request.origin);
            abilities.take_uses().iter().map(|used| used.outcome).collect::<Vec<_>>()
        };
        assert_eq!(throw(&request, 0), ["accepted"]);
        // The client repeats a throw until it is confirmed.
        assert!(throw(&request, 1).is_empty());
        request.echo.sequence += 1;
        assert_eq!(throw(&request, 2), ["refused-known-object-id"]);
        request.object_ids[0].low += 1; request.object_ids[1].low += 1;
        assert_eq!(throw(&request, 3), ["refused-not-ready"]);
        request.echo.sequence += 1;
        request.variant = 1;
        assert_eq!(throw(&request, 4), ["refused-unexpected-request"]);
        assert!(abilities.readiness(&inventory).refill_at.is_some());
    }

    #[test]
    fn a_captured_turret_throw_is_owned_deduplicated_and_refills_only_after_destruction() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-turret-throw-input")).unwrap();
        let mut request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(5).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[0], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        request.item.low += 1;
        assert!(abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, 0, request.origin).is_empty());
        request.item.low -= 1;
        assert!(!abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, request.input_clock as u64, request.origin).is_empty());
        let instance = abilities.deployment.unwrap().instance;
        assert!(abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1, request.input_clock as u64, request.origin).is_empty());
        abilities.tick(build, &mut inventory, &mut ids, 86_400_000, 0);
        abilities.tick(build, &mut inventory, &mut ids, 86_400_001, 0);
        assert_eq!(abilities.deployment.unwrap().instance, instance);
        assert_eq!(abilities.deployment_refill.unwrap().1, u64::MAX);
        assert!(abilities.damage_deployment(250., 86_400_002));
        assert_eq!(abilities.deployment_refill.unwrap().1, 86_440_002);
        abilities.tick(build, &mut inventory, &mut ids, 86_440_001, 0);
        assert!(abilities.deployment.is_none() && abilities.deployment_refill.is_some());
        abilities.tick(build, &mut inventory, &mut ids, 86_440_002, 0);
        assert!(abilities.deployment_refill.is_none());
        request.echo.sequence += 1;
        request.object_ids[0].low += 1; request.object_ids[1].low += 1;
        assert!(!abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 86_440_003,
            request.input_clock as u64, request.origin).is_empty());
        assert!(!abilities.end_skill_uses(build, &ids).is_empty() || abilities.deployment.is_none());
        assert!(abilities.deployment.is_none());
    }

    #[test]
    fn firebomb_uses_server_position_once_and_refills_after_fire_and_native_cooldown() {
        let build = season3();
        let frame = Message::parse(&fixture!("season3-firebomb-throw-input")).unwrap();
        let request = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(0).unwrap();
        let mut inventory = Inventory::starting_at(request.item.low);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        assert!(!abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1000,
            request.input_clock as u64, [1., 2., 3.]).is_empty());
        assert_eq!(abilities.deployment_refill.unwrap().1, 36_000);
        assert!(abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1001,
            request.input_clock as u64, [4., 5., 6.]).is_empty());
        abilities.tick(build, &mut inventory, &mut ids, 1001, request.input_clock as u64);
        let blasts = abilities.take_firebombs(1001);
        assert_eq!(blasts.len(), 1);
        assert!(blasts[0].1);
        assert_eq!(blasts[0].0.position(), [1., 2., 3.]);
        assert!(abilities.take_firebombs(1001).is_empty());
        assert!(!abilities.take_firebombs(1501)[0].1, "persistent fire does not repeat the blast");
        abilities.tick(build, &mut inventory, &mut ids, 6000, 0);
        assert!(abilities.take_firebombs(6000).is_empty());
        abilities.tick(build, &mut inventory, &mut ids, 35_999, 0);
        assert!(abilities.deployment_refill.is_some());
        abilities.tick(build, &mut inventory, &mut ids, 36_000, 0);
        assert!(abilities.deployment_refill.is_none());
    }

    #[test]
    fn hijack_cooldowns_follow_the_answer_and_practice_refill() {
        let item = Id::from_guid("5C421F5C60B5E59B0005501B5E3FE613").unwrap();
        let Some(Mechanic::Hijack(hijack)) = content::get().ability(item).unwrap().mechanic else { panic!("Hijack") };
        let mut abilities = Abilities::new(None);
        assert!(abilities.hijack_ready(0));
        abilities.hijack_answered(&hijack, true, 1_000);
        assert!(!abilities.hijack_ready(20_999) && abilities.hijack_ready(21_000), "20 s after a takeover");
        abilities.hijack_answered(&hijack, false, 30_000);
        assert!(!abilities.hijack_ready(34_999) && abilities.hijack_ready(35_000), "5 s after an empty answer");
        let mut practice = Abilities::new(Some(Refill { ability_ms: 225, ultimate_ms: 1000, gadget_ms: 5000 }));
        practice.hijack_answered(&hijack, true, 1_000);
        assert!(practice.hijack_ready(1_225), "Practice's refill graph removes the cooldown");
    }

    #[test]
    fn a_spiderbot_stop_reaches_every_view_and_a_delayed_tick_keeps_client_time() {
        let item = Id::from_guid("93D3086562B5BA440011B9FB1942B98B").unwrap();
        let Some(Mechanic::DeployedNpc(npc)) = content::get().ability(item).unwrap().mechanic else { panic!("Spiderbot") };
        let mut request = crate::game::input::decode(season3(), &Message::parse(&fixture!("season3-spiderbot-throw-input")).unwrap().body,
            LOCAL_PLAYER, None).unwrap().throws.remove(0);
        request.end.position = [0.; 3];
        let mut deployment = Deployment::accepted(&request, npc, item, request.input_clock, 0,
            Id { low: 0x201, ..LOCAL_PLAYER }, Id { low: 0x8000_0001, ..LOCAL_PLAYER });
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&deployment.npc_resources());
        ids.add(&deployment.graph_ids());
        deployment.update(LOCAL_PLAYER, 10_000, 0, season3(), &ids);
        deployment.update(LOCAL_PLAYER, 10_001, 0, season3(), &ids);
        deployment.restart_animation(0);
        deployment.mark_animated();
        let mut abilities = Abilities::new(None);
        abilities.deployment = Some(deployment);
        assert!(!abilities.steer_deployment(season3(), [20., 0., 0.], None, None, 10_002, &ids).is_empty());
        abilities.shown.clear();
        abilities.steer_deployment(season3(), [20., 0., 0.], None, None, 10_502, &ids);
        let pos = abilities.deployment.unwrap().position();
        assert!((pos[0] - 3.5).abs() < 0.001, "a half-second tick covers 3.5 m, as the client does");
        assert!(!abilities.steer_deployment(season3(), pos, None, None, 10_503, &ids).is_empty());
        let Some(Shown::DeploymentMoved(_, stop)) = abilities.shown.last() else { panic!("observers need the stop plan") };
        assert_eq!(stop.plan_id, 2);
        assert!(stop.points.iter().all(|point| point.speed == 0.));
        assert!(abilities.bot_route.path.is_empty());
        assert!(abilities.steer_deployment(season3(), pos, None, None, 10_504, &ids).is_empty(), "no repeated stop");
    }

    fn opcodes(bytes: &[u8]) -> Vec<u16> {
        let mut reader = FrameReader::default(); reader.push(bytes);
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap().opcode).collect()
    }

    #[test]
    fn spiderbot_expiry_and_destruction_start_the_hud_cooldown_before_refilling() {
        let build = season3();
        let spiderbot = Id::from_guid("93D3086562B5BA440011B9FB1942B98B").unwrap();
        let Some(Mechanic::DeployedNpc(npc)) = content::get().ability(spiderbot).unwrap().mechanic else { panic!("Spiderbot") };
        for (destroyed, refill) in [(false, None), (true, None), (false, Some(Refill { ability_ms: 225, ultimate_ms: 1000, gadget_ms: 5000 }))] {
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let mut inventory = Inventory::default();
            inventory.grant_skills(build, LOCAL_PLAYER, spiderbot, content::get().faction(6).unwrap().ultimate, &mut ids);
            let item = inventory.ability().unwrap().0;
            let mut request = crate::game::input::decode(build, &Message::parse(&fixture!("season3-spiderbot-throw-input")).unwrap().body,
                LOCAL_PLAYER, None).unwrap().throws.remove(0);
            request.item = item;
            let mut abilities = Abilities::new(refill);
            let thrown = abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 0, request.input_clock as u64, request.origin);
            assert!(abilities.deployment.is_some());
            // Cooldown starts as soon as the Spiderbot is summoned.
            assert!(opcodes(&thrown).contains(&build.events.agent_actions));
            let delay = refill.map_or(npc.cooldown_ms, |refill| refill.ability_ms);
            let ready_at = abilities.deployment_refill.unwrap().1;
            let deploy_at = ready_at - delay;
            if refill.is_some() {
                // In practice range, the short ability refill finishes while the bot is still alive.
                let ammo = inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 1, reserve: 0 })], &ids);
                let ready = abilities.tick(build, &mut inventory, &mut ids, ready_at, ready_at);
                assert!(ready.windows(ammo.len()).any(|window| window == ammo));
                assert!(abilities.deployment_refill.is_none());
                continue;
            }
            abilities.tick(build, &mut inventory, &mut ids, 10_000, 10_000);
            abilities.tick(build, &mut inventory, &mut ids, 10_001, 10_001);
            let end = if destroyed {
                abilities.damage_deployment(100., 12_000);
                // Destroying the bot early must not reset the 40 s cooldown that started on summon.
                assert_eq!(abilities.deployment_refill.unwrap().1, ready_at);
                12_000
            } else { deploy_at + npc.lifetime_ms.unwrap() };
            let next_sequence = inventory.sequence() + 1;
            let now = end + 100;
            let ended = abilities.tick(build, &mut inventory, &mut ids, now, now);
            let expected = SkillCooldownAction::start(build, LOCAL_PLAYER, next_sequence, npc.equip_script,
                (ready_at - now) as f32 / 1000., &ids).unwrap();
            assert!(ended.windows(expected.len()).any(|window| window == expected));
            assert!(abilities.deployment.is_none());
            let ammo = inventory::ammo_snapshot(build, LOCAL_PLAYER, &[(item, Ammo { clip: 1, reserve: 0 })], &ids);
            let waiting = abilities.tick(build, &mut inventory, &mut ids, ready_at - 1, ready_at - 1);
            assert!(!waiting.windows(ammo.len()).any(|window| window == ammo));
            let ready = abilities.tick(build, &mut inventory, &mut ids, ready_at, ready_at);
            assert!(ready.windows(ammo.len()).any(|window| window == ammo));
            assert!(abilities.deployment_refill.is_none());
        }
    }

    #[test]
    fn blitz_shield_cooldown_is_independent_of_ultimate_charge() {
        let build = season3();
        let shield = Id::from_guid("08F4C1EE61D65F310002D0A725C42BFD").unwrap();
        let aegis = content::get().faction(8).unwrap().ultimate;
        let Some(Mechanic::DeployedField(field)) = content::get().ability(shield).unwrap().mechanic
            else { panic!("Blitz Shield has a deployment graph"); };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut inventory = Inventory::default();
        inventory.grant_skills(build, LOCAL_PLAYER, shield, aegis, &mut ids);
        let mut abilities = Abilities::new(None);
        let mut request = StartRequest { actor: LOCAL_PLAYER,
            scripts: [field.deploy_script, field.equip_script, field.equip_script],
            instance: Id { high: 1, low: 42 }, arguments: Vec::new(), flags: field.flags, reused_instance: false };

        let raised = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).unwrap();
        assert!(opcodes(&raised).contains(&build.events.shield_state.unwrap()));
        assert!(abilities.shield_part().is_some());
        assert!(abilities.healing_areas(0).is_empty());
        assert_eq!(abilities.minimum_health(120., 0), 0.);
        abilities.add_charge(build, &inventory, ChargeEvent::Kill, &ids);
        assert_eq!(abilities.ultimate_charge, 100);

        let lowered = abilities.end_ability_field(build, &mut inventory, &ids, 2000);
        assert!(opcodes(&lowered).contains(&build.events.shield_state.unwrap()));
        assert!(abilities.shield_part().is_none());
        let (_, ready_at) = abilities.deployment_refill.unwrap();
        request.instance.low += 1;
        let rejected = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, ready_at - 1, [0.; 3]).unwrap();
        assert!(opcodes(&rejected).contains(&build.events.skill_stop));
        assert!(abilities.shield_part().is_none());
        abilities.tick(build, &mut inventory, &mut ids, ready_at, ready_at);
        request.instance.low += 1;
        abilities.on_skill_start(build, &mut inventory, &request, &mut ids, ready_at, [0.; 3]).unwrap();
        assert!(abilities.shield_part().is_some());
        assert_eq!(abilities.ultimate_charge, 100);
    }

    #[test]
    fn a_client_run_ability_is_acknowledged_and_cools_down_when_its_user_reports_it() {
        let build = season3();
        let eagle_vision = Id::from_guid("D678526962E956370002E13FA9E01A0D").unwrap();
        let assassins = content::get().faction(9).unwrap();
        let Some(Mechanic::DeployedField(field)) = content::get().ability(eagle_vision).unwrap().mechanic
            else { panic!("Eagle Vision has a deployment graph"); };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut inventory = Inventory::default();
        inventory.grant_skills(build, LOCAL_PLAYER, eagle_vision, assassins.ultimate, &mut ids);
        let mut abilities = Abilities::new(None);
        let request = StartRequest { actor: LOCAL_PLAYER, scripts: [field.deploy_script, field.equip_script, field.equip_script],
            instance: Id { high: 1, low: 42 }, arguments: Vec::new(), flags: field.flags, reused_instance: false };

        let started = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).unwrap();
        assert!(opcodes(&started).contains(&build.events.skill_start));
        assert!(!opcodes(&started).contains(&build.events.shield_state.unwrap()), "no shield is raised");
        assert!(abilities.ability_field.is_some() && abilities.field.is_none(), "the ultimate slot stays free");
        let frame = Message::parse(&fixture!("season3-biovida-cooldown-input")).unwrap();
        let mut reported = crate::game::input::decode(build, &frame.body, LOCAL_PLAYER, None).unwrap().skill_cooldowns.remove(0);
        reported.script = field.equip_script;
        let ended = abilities.on_cooldowns(build, &mut inventory, &[reported], &mut ids, 5_000);
        assert!(opcodes(&ended).contains(&build.events.skill_stop));
        assert!(opcodes(&ended).contains(&build.events.agent_actions), "the server supplies the cooldown when stopping the graph");
        assert!(!opcodes(&ended).contains(&build.events.shield_state.unwrap()));
        assert_eq!(abilities.deployment_refill.unwrap().1, 35_000);
        let rejected = abilities.on_skill_start(build, &mut inventory, &StartRequest { instance: Id { low: 43, ..request.instance }, ..request.clone() }, &mut ids, 34_999, [0.; 3]).unwrap();
        assert!(opcodes(&rejected).contains(&build.events.skill_stop));
        abilities.tick(build, &mut inventory, &mut ids, 35_000, 35_000);
        let accepted = abilities.on_skill_start(build, &mut inventory, &StartRequest { instance: Id { low: 44, ..request.instance }, ..request }, &mut ids, 35_000, [0.; 3]).unwrap();
        assert!(opcodes(&accepted).contains(&build.events.skill_start));
        let expired = abilities.tick(build, &mut inventory, &mut ids, 60_000, 60_000);
        assert!(opcodes(&expired).contains(&build.events.agent_actions), "expiry starts the HUD cooldown even with no client report");
        assert_eq!(abilities.deployment_refill.unwrap().1, 90_000);
    }

    #[test]
    fn match_rewards_recharge_a_spent_field_without_expiry_erasing_earned_charge() {
        let build = season3();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut inventory = Inventory::default();
        inventory.grant_skills(build, LOCAL_PLAYER, content::items::BIOVIDA_BOOST, supremo, &mut ids);
        let mut abilities = Abilities::new(None);
        abilities.select_ultimate(build, supremo, true, &ids);
        let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        for _ in 0..19 { abilities.add_charge(build, &inventory, ChargeEvent::Kill, &ids); }
        assert_eq!(abilities.ultimate_charge, 1900);
        assert_eq!(abilities.select_ultimate(build, supremo, false, &ids),
            events::ultimate_snapshot(build, LOCAL_PLAYER, 1900, &ids), "replacing skills preserves earned charge in the HUD");
        let rejected = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).unwrap();
        assert!(opcodes(&rejected).contains(&build.events.skill_stop));
        assert!(abilities.field.is_none(), "a predicted ultimate cannot spend more than the server awarded");
        abilities.add_charge(build, &inventory, ChargeEvent::DamageAssist, &ids);
        abilities.add_charge(build, &inventory, ChargeEvent::KillAssist, &ids);
        assert_eq!(abilities.ultimate_charge, 2000);
        assert!(abilities.add_charge(build, &inventory, ChargeEvent::SkillDestroyed, &ids).is_empty(), "charge is bounded");
        request.instance.low += 1;
        abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).unwrap();
        abilities.on_node_finished(build, skills::NodeFinished { instance: request.instance, node: 42785 }, &ids, 500, false);
        assert_eq!(abilities.ultimate_charge, 0);
        for _ in 0..10 { abilities.add_charge(build, &inventory, ChargeEvent::Kill, &ids); }
        abilities.tick(build, &mut inventory, &mut ids, 10_500, 10_500);
        assert!(abilities.field.is_none());
        assert_eq!(abilities.ultimate_charge, 1000, "the field consumes charge on deployment, not on expiry");
        abilities.end_skill_uses(build, &ids);
        assert_eq!(abilities.ultimate_charge, 1000, "changing the selected ability cannot refill an ultimate");
        for _ in 0..20 { abilities.add_charge(build, &inventory, ChargeEvent::SkillDestroyed, &ids); }
        request.instance.low += 1;
        let accepted = abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 10_501, [0.; 3]).unwrap();
        assert!(opcodes(&accepted).contains(&build.events.skill_start), "earned charge permits another use");
    }

    #[test]
    fn supremo_protection_is_bounded_by_its_owned_deploy_event_and_native_timeout() {
        use crate::game::player::{Applied, Phase, Player};
        let build = season3();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        for event in [false, true] {
            let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let mut player = Player::new(None, Default::default());
            player.phase = Phase::Playing;
            player.applied = Some(Applied { faction: 7, ability: content::items::BIOVIDA_BOOST, character: None });
            player.inventory.grant_skills(build, LOCAL_PLAYER, content::items::BIOVIDA_BOOST, supremo, &mut ids);
            player.abilities.ultimate_charge = 2000;
            let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
            let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
            player.on_skill_start(build, &request, &mut ids, 1000).unwrap();
            assert!(player.abilities.healing_areas(1000).is_empty());
            assert_eq!(player.take_damage(build, 1000., 1100), (0., 0));
            assert_eq!(player.health, 100., "protection cannot heal through an incoming hit");
            let wrong_instance = skills::NodeFinished { instance: Id::NULL, node: 42785 };
            let wrong_node = skills::NodeFinished { instance: request.instance, node: 39936 };
            assert!(player.abilities.on_node_finished(build, wrong_instance, &ids, 1200, false).is_empty());
            assert!(player.abilities.on_node_finished(build, wrong_node, &ids, 1200, false).is_empty());
            let deployed_at = if event {
                let done = skills::NodeFinished { instance: request.instance, node: 42785 };
                assert!(!player.abilities.on_node_finished(build, done, &ids, 1500, false).is_empty());
                assert!(player.abilities.on_node_finished(build, done, &ids, 1501, false).is_empty());
                1500
            } else {
                player.abilities.tick(build, &mut player.inventory, &mut ids, 2000, 2000);
                2000
            };
            assert_eq!(player.abilities.healing_areas(deployed_at)[0].remaining_ms, 10_000);
            assert_eq!(player.take_damage(build, 1000., deployed_at), (100., 100), "deployed fields do not keep activation protection");
            assert!(!player.alive());
        }
    }

    #[test]
    fn deployed_supremo_survives_respawn_and_faction_changes_without_free_charge() {
        use crate::game::player::{Applied, Phase, Player};
        let build = season3();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let biovida = content::items::BIOVIDA_BOOST;
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut player = Player::new(None, Default::default());
        player.phase = Phase::Playing;
        player.applied = Some(Applied { faction: 7, ability: biovida, character: None });
        player.faction = Some((7, biovida, 1));
        player.inventory.grant_skills(build, LOCAL_PLAYER, biovida, supremo, &mut ids);
        player.abilities.ultimate_charge = 2000;
        let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        player.on_skill_start(build, &request, &mut ids, 0).unwrap();
        player.abilities.on_node_finished(build, skills::NodeFinished { instance: request.instance, node: 42785 }, &ids, 500, false);
        player.on_respawn(build, &mut ids, 1000).unwrap();
        assert_eq!(player.abilities.field.unwrap().instance, request.instance);
        assert_eq!(player.abilities.ultimate_charge, 0);
        player.faction = Some((8, content::items::MAG_BARRIER, 2));
        player.apply_faction(build, &mut ids, 2000);
        assert_eq!(player.applied.unwrap().faction, 8);
        assert_eq!(player.abilities.field.unwrap().instance, request.instance);
        assert_eq!(player.abilities.ultimate_charge, 0);
        player.faction = Some((7, biovida, 3));
        player.apply_faction(build, &mut ids, 2500);
        player.abilities.add_charge(build, &player.inventory, ChargeEvent::Kill, &ids);
        player.faction = Some((7, Id::from_guid("2736EF8C5E3874D00004E7BEEE0A72DB").unwrap(), 4));
        player.apply_faction(build, &mut ids, 3000);
        assert_eq!(player.abilities.ultimate_charge, 100, "an ability change preserves earned charge");
        assert_eq!(player.abilities.healing_areas(3000).len(), 1);
        player.abilities.tick(build, &mut player.inventory, &mut ids, 10_500, 10_500);
        assert!(player.abilities.field.is_none());
        assert_eq!(player.abilities.ultimate_charge, 100);
    }

    #[test]
    fn a_deployed_field_stays_spent_in_a_match_after_it_ends() {
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let Some(Mechanic::DeployedField(deployed)) = content::get().ability(supremo).unwrap().mechanic else { panic!("Medico Supremo mechanic") };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut abilities = Abilities::new(None);
        let mut field = Field::accepted(supremo, deployed, LOCAL_PLAYER, [0.; 3], 0);
        field.deploy(0);
        abilities.field = Some(field);
        abilities.tick(season3(), &mut Inventory::default(), &mut ids, deployed.duration_ms - 1, 0);
        assert_eq!(abilities.ultimate_charge, 0, "it stays spent while it runs");
        abilities.tick(season3(), &mut Inventory::default(), &mut ids, deployed.duration_ms, 0);
        assert!(abilities.ultimate_charge == 0 && abilities.field.is_none());
    }

    #[test]
    fn supremo_deploys_at_position_when_slam_completes() {
        let build = season3();
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut inventory = Inventory::default();
        inventory.grant_skills(build, LOCAL_PLAYER, content::items::BIOVIDA_BOOST, supremo, &mut ids);
        let mut abilities = Abilities::new(None);
        abilities.ultimate_charge = 2000;
        let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 1000, [0., 0., 0.]).unwrap();
        // Player sprints 7 m during the slam animation before Deploy_Supremo (node 42785) fires.
        abilities.track_pending_field_position([7., 0., 0.]);
        abilities.on_node_finished(build, skills::NodeFinished { instance: request.instance, node: 42785 }, &ids, 1600, false);
        assert_eq!(abilities.healing_areas(1600)[0].position, Some([7., 0., 0.]));
        // Moving after deployment leaves the backpack stationary where it landed.
        abilities.track_pending_field_position([20., 0., 0.]);
        assert_eq!(abilities.healing_areas(1700)[0].position, Some([7., 0., 0.]));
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
            abilities.ultimate_charge = 2000;
            let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
            let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
            assert!(opcodes(&abilities.on_skill_start(build, &mut inventory, &request, &mut ids, 0, [0.; 3]).unwrap())
                .contains(&build.events.skill_start));
            abilities.on_node_finished(build, skills::NodeFinished { instance: request.instance, node: 42785 }, &ids, 0, false);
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
    fn season2_throws_the_older_hunting_spiderbot() {
        // Season 2 has only the older Spiderbot deployment graph: its own template, no v2 child graph, a hunter.
        let frame = Message::parse(&fixture!("season3-spiderbot-throw-input")).unwrap();
        let request = crate::game::input::decode(season3(), &frame.body, LOCAL_PLAYER, None).unwrap().throws.remove(0);
        let faction = content::get().faction(1).unwrap();
        for build in [season3(), season2()] {
            let mut inventory = Inventory::starting_at(request.item.low);
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER]);
            inventory.grant_skills(build, LOCAL_PLAYER, faction.abilities[1], faction.ultimate, &mut ids);
            let mut abilities = Abilities::new(None);
            abilities.on_throws(build, &mut inventory, std::slice::from_ref(&request), &mut ids, 1000, request.input_clock as u64, [0.; 3]);
            let mut deployment = abilities.deployment.expect("a thrown Spiderbot");
            assert_eq!(deployment.hunter(), build.spiderbot_hunter);
            let Some(hunter) = build.spiderbot_hunter else { continue };
            // The jump lands after its duration; the bot rides the victim until the shock ends.
            deployment.attack(7, 2_000);
            assert_eq!((deployment.prey(), deployment.shocking(2_000 + hunter.jump_ms - 1)), (Some(7), None));
            assert_eq!(deployment.shocking(2_000 + hunter.jump_ms), Some(7));
            assert!(!deployment.expired(2_000 + hunter.jump_ms + hunter.shock_ms - 1));
            assert!(deployment.expired(2_000 + hunter.jump_ms + hunter.shock_ms));
        }
        assert!(season3().spiderbot_hunter.is_none() && season2().spiderbot_hunter.is_some());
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
        let mut deployed = Field::accepted(supremo, field, Id { low: 42, ..LOCAL_PLAYER }, [0.; 3], 0);
        deployed.deploy(0);
        abilities.field = Some(deployed);
        let areas = abilities.healing_areas(1);
        assert_eq!(areas.len(), 2);
        assert!(areas.iter().any(|area| Some(area.heal) == items::thrown_script().area_heal));
        let content::FieldEffect::Healing { area_heal, .. } = field.effect else { panic!("Supremo heals"); };
        assert!(areas.iter().any(|area| area.heal == area_heal));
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

    #[test]
    fn flash_shield_lifecycle_drains_charge_triggers_flash_cooldown_and_tears_down_on_swap_or_disrupt() {
        use crate::game::skills::flash_shield::{DEPLOY_SCRIPT, EQUIP_SCRIPT, FLASH_SHOOT_LISTENER_NODE, ITEM, SHIELD_BODY_PART, SIDEARM_ITEM};
        let gsk = content::get().faction(11).unwrap();
        assert_eq!(gsk.ultimate, ITEM);
        for build in [season2(), season3()] {
            let mut inventory = Inventory::starting_at(0x7000);
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let loadout = &content::get().loadouts[0];
            inventory.grant(build, LOCAL_PLAYER, loadout, &mut ids).unwrap();
            inventory.grant_skills(build, LOCAL_PLAYER, gsk.abilities[0], gsk.ultimate, &mut ids);

            let mut abilities = Abilities::new(None);
            abilities.select_ultimate(build, gsk.ultimate, true, &ids);
            let _ = abilities.admin_charge(build, &inventory, 2000, &ids).unwrap();

            let req = StartRequest {
                actor: LOCAL_PLAYER,
                scripts: [DEPLOY_SCRIPT, EQUIP_SCRIPT, EQUIP_SCRIPT],
                instance: Id { low: 0x8001, high: 1 },
                arguments: Vec::new(),
                flags: 12,
                reused_instance: false,
            };
            let started = abilities.on_skill_start(build, &mut inventory, &req, &mut ids, 1_000, [1., 0., 2.]).unwrap();
            assert!(opcodes(&started).contains(&build.events.skill_start));
            if let Some(shield_evt) = build.events.shield_state {
                assert!(opcodes(&started).contains(&shield_evt));
            }
            assert_eq!(abilities.shield_part(), Some(SHIELD_BODY_PART));
            assert_eq!(abilities.shield_melee(50.0, None), (70.0, ITEM));
            assert!(inventory.has_sidearm());
            assert!(abilities.ongoing(1_000).iter().any(|s| matches!(s, Shown::FlashShield(..))));

            // 40s linear drain publishes snapshots and ends on expiry.
            let mid = abilities.tick(build, &mut inventory, &mut ids, 21_000, 21_000);
            assert!(opcodes(&mid).contains(&build.events.health_snapshot));
            assert_eq!(abilities.flash_shield.unwrap().charge_at(21_000), 1000);

            // Flash node trigger obeys 5 s cooldown.
            let nf = skills::NodeFinished { instance: req.instance, node: FLASH_SHOOT_LISTENER_NODE };
            // An aimed press fires the sidearm without flashing or spending the cooldown.
            // The graph gives an unanswered press up five seconds later and takes the shield down with it.
            let answered = usize::from(build.flash_shield_wait_node.is_some());
            assert_eq!(opcodes(&abilities.on_node_finished(build, nf, &ids, 20_900, true)).len(), answered);
            assert!(abilities.take_flash_shield_flashes().is_empty());
            let flash1 = abilities.on_node_finished(build, nf, &ids, 21_000, false);
            assert_eq!(opcodes(&flash1).len(), usize::from(build.flash_shield_wait_node.is_some()));
            assert_eq!(abilities.take_flash_shield_flashes().len(), 1);
            assert_eq!(opcodes(&abilities.on_node_finished(build, nf, &ids, 25_999, false)).len(), answered);
            assert_eq!(abilities.take_flash_shield_flashes().len(), 0);
            abilities.on_node_finished(build, nf, &ids, 26_000, false);
            assert_eq!(abilities.take_flash_shield_flashes().len(), 1);

            // Equipping the modified 93R keeps Flash Shield running; swapping to primary tears it down.
            assert!(abilities.on_equip(build, Id { low: 0x8100, high: 1 }, SIDEARM_ITEM, &mut inventory, &ids, 26_100, 1).is_empty());
            assert!(abilities.flash_shield_active(26_100));
            let primary_id = inventory.ammunition().into_iter().map(|(id, _)| id).find(|&id| !inventory.is_skill_weapon(id)).unwrap();
            let swapped = abilities.on_equip(build, primary_id, loadout.primary.item_type, &mut inventory, &ids, 26_200, 2);
            assert!(opcodes(&swapped).contains(&build.events.skill_stop));
            assert!(!abilities.flash_shield_active(26_200));
            assert!(!inventory.has_sidearm());
            assert!(abilities.take_shown().iter().any(|s| matches!(s, Shown::FieldStopped { instance } if *instance == req.instance)));

            // Re-activate, then test Disrupt teardown & expiry teardown.
            let _ = abilities.admin_charge(build, &inventory, 2000, &ids).unwrap();
            let req2 = StartRequest { instance: Id { low: 0x8002, high: 1 }, ..req.clone() };
            let _ = abilities.on_skill_start(build, &mut inventory, &req2, &mut ids, 30_000, [0.; 3]).unwrap();
            let emp = abilities.disrupt(build, &mut inventory, &ids, 34_000, false);
            assert!(!opcodes(&emp).contains(&build.events.skill_stop), "an EMP never ends a running ultimate");
            assert!(abilities.flash_shield_active(34_000));
            let disrupted = abilities.disrupt(build, &mut inventory, &ids, 35_000, true);
            assert!(opcodes(&disrupted).contains(&build.events.skill_stop));
            assert!(!abilities.flash_shield_active(35_000));
            assert!(!inventory.has_sidearm());

            let _ = abilities.admin_charge(build, &inventory, 2000, &ids).unwrap();
            let req3 = StartRequest { instance: Id { low: 0x8003, high: 1 }, ..req };
            let _ = abilities.on_skill_start(build, &mut inventory, &req3, &mut ids, 40_000, [0.; 3]).unwrap();
            let expired = abilities.tick(build, &mut inventory, &mut ids, 80_000, 80_000);
            assert!(opcodes(&expired).contains(&build.events.skill_stop));
            assert!(!abilities.flash_shield_active(80_000));
            assert!(!inventory.has_sidearm());
        }
    }

    #[test]
    fn gsk_equip_scripts_and_refill_cooldown_reset_behave_cleanly() {
        let gsk = content::get().faction(11).unwrap();
        let build = season3();
        let mut inventory = Inventory::starting_at(0x9000);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let loadout = &content::get().loadouts[0];
        inventory.grant(build, LOCAL_PLAYER, loadout, &mut ids).unwrap();

        // ADS (abilities[1]): no reply when ready, stop when locked/on cooldown, unlock on reset_cooldowns.
        inventory.grant_skills(build, LOCAL_PLAYER, gsk.abilities[1], gsk.ultimate, &mut ids);
        let Some(Mechanic::DeployedNpc(ads)) = content::get().ability(gsk.abilities[1]).unwrap().mechanic else { panic!("ADS") };
        let mut abilities = Abilities::new(None);
        let equip_req = StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [ads.equip_script, Id::NULL, Id::NULL],
            instance: Id { low: 0xa001, high: 1 },
            arguments: Vec::new(),
            flags: 0,
            reused_instance: false,
        };
        // An accepted use is left to the client's prediction: its throw names the trajectory instance.
        assert!(abilities.on_skill_start(build, &mut inventory, &equip_req, &mut ids, 100, [0.; 3]).is_none());

        let traj_req = StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [Id::from_guid("DC69F1666407DEEA0002FF1E3003F283").unwrap(), ads.equip_script, ads.equip_script],
            instance: Id { low: 0xa002, high: 1 },
            arguments: vec![skills::Argument { type_name: "SkillScriptDeployInfoDataType".into(), text: "ThrowId = 1".into() }],
            flags: 1,
            reused_instance: false,
        };
        assert!(abilities.on_skill_start(build, &mut inventory, &traj_req, &mut ids, 110, [0.; 3]).is_none());
        assert!(ids.index(traj_req.instance).is_none(), "the throw's first object must stay unknown");

        abilities.lock_until(5_000);
        let locked_req = StartRequest { instance: Id { low: 0xa004, high: 1 }, ..equip_req };
        let stopped = abilities.on_skill_start(build, &mut inventory, &locked_req, &mut ids, 200, [0.; 3]).unwrap();
        assert!(opcodes(&stopped).contains(&build.events.skill_stop));
        let reset = abilities.reset_cooldowns(build, &mut inventory, &mut ids);
        assert!(opcodes(&reset).contains(&build.events.health_snapshot));
        assert!(!abilities.locked(200));
        let unlocked_req = StartRequest { instance: Id { low: 0xa005, high: 1 }, ..locked_req };
        assert!(abilities.on_skill_start(build, &mut inventory, &unlocked_req, &mut ids, 201, [0.; 3]).is_none());

        // Shock Wire (abilities[0]): equip acks when spools > 0 and stops when locked.
        inventory.grant_skills(build, LOCAL_PLAYER, gsk.abilities[0], gsk.ultimate, &mut ids);
        let Some(Mechanic::ShockWire(wire)) = content::get().ability(gsk.abilities[0]).unwrap().mechanic else { panic!("ShockWire") };
        let wire_equip = StartRequest {
            actor: LOCAL_PLAYER,
            scripts: [wire.equip_script, Id::NULL, Id::NULL],
            instance: Id { low: 0xa003, high: 1 },
            arguments: Vec::new(),
            flags: 0,
            reused_instance: false,
        };
        let wire_ack = abilities.on_skill_start(build, &mut inventory, &wire_equip, &mut ids, 300, [0.; 3]).unwrap();
        assert!(opcodes(&wire_ack).contains(&build.events.skill_start));

        // A client-placed wire (S2) gets the ground raycast for its deploy's child instance, whose ID it learns first.
        let placed = StartRequest {
            scripts: [wire.deploy_script, wire.equip_script, wire.equip_script],
            instance: Id { low: 0xa0f0, high: 1 },
            arguments: vec![skills::Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(),
                text: "{ TrajectoryDirectionOnEnd = 0 0 0, Transform = { 1 0 0 2, 0 1 0 0, 0 0 1 3, 0 0 0 1, }, Type = \"AimedQuick\", }".to_owned() }],
            flags: 9,
            ..wire_equip
        };
        abilities.on_skill_start(build, &mut inventory, &placed, &mut ids, 400, [0.; 3]).unwrap();
        let raycast = abilities.resolve_shock_wires(build, None, None, &ids);
        assert_eq!(opcodes(&raycast), [build.events.graph_outputs.unwrap()]);
    }
}
