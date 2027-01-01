//! Lockout, EMPs and the Spiderbots' areas: what each sweep does to the hostile players and devices inside it.
use super::*;
use super::super::{collision::{self, Collision, Query}, damage_feedback, events::{self, TalentRuleState}, progression, skills,
    talents::{Disruption, Shock}};
use crate::content::{DestroyedScore, GrenadeEffect, Lockout, SelfStatus, ShockPunch};

struct Sweep {
    key: (usize, Id),
    /// The player whose side it works for.
    controller: usize,
    team: Option<team::Team>,
    position: [f32; 3],
    /// Where an EMP's burst starts and the map whose walls stop it; Lockout passes through walls.
    from: [f32; 3],
    cover: Option<Collision>,
    lockout: Lockout,
    radius: f32,
    height: Option<f32>,
    stun: Option<(ShockPunch, Id)>,
    /// A standing area reapplies its status while a player stays inside; a sweep reaches each once.
    standing: bool,
    /// Lockout and the EMP also cancel abilities and damage devices; the v1 Spiderbot's shock does not.
    disrupts: bool,
    /// The riding v1 Spiderbot shocks only the player it jumped at.
    shock: Option<(usize, Shock)>,
    /// What a disrupting sweep does to a hostile device: Lockout and the Spiderbot destroy it.
    device_damage: f32,
    /// An EMP (Lockout is not): EMP-immune objects take their own authored damage from it.
    emp: bool,
    /// The item that made it, for challenge statistics.
    weapon: Id,
    /// The controller's EMP impact graph and the node waiting for the agents caught.
    report: Option<(Id, i32)>,
}

/// Agents an EMP grenade caught: its thrower, their waiting graph and node, and the agent as they name it.
type Caught = Vec<(usize, (Id, i32), Id)>;

impl Sweep {
    /// A sweep that disrupts players once and destroys devices, as Lockout does.
    fn new(key: (usize, Id), team: Option<team::Team>, position: [f32; 3], lockout: Lockout, weapon: Id) -> Self {
        Self { key, controller: key.0, team, position, from: above(position, 0.1), cover: None, lockout, radius: lockout.radius, height: None, stun: None, standing: false,
            disrupts: true, shock: None, device_damage: f32::MAX, emp: false, weapon, report: None }
    }

    fn contains(&self, position: [f32; 3]) -> bool {
        let inside = match self.height {
            None => distance(self.position, position) <= self.radius,
            Some(top) => (self.position[0] - position[0]).hypot(self.position[2] - position[2]) <= self.radius
                && position[1] <= self.position[1] + top && position[1] + SOLDIER_HEIGHT >= self.position[1],
        };
        inside && self.cover.as_ref().is_none_or(|map| [0.25, BODY_HEIGHT].into_iter()
            .any(|height| !map.blocked(self.from, above(position, height), Query::Shot)))
    }

    fn hostile(&self, conn: usize, team: Option<team::Team>) -> bool {
        self.controller != conn && self.team.is_some() && team.is_some() && self.team != team
    }

    /// Whether it damages or disables a device of `conn`'s at `position`.
    fn disrupts_device(&self, conn: usize, team: Option<team::Team>, position: [f32; 3]) -> bool {
        self.disrupts && self.hostile(conn, team) && self.contains(position)
    }
}

/// The status of an area without Lockout's delay and growth.
fn instant(status_action: Id, status_script: Id, radius: f32, status_ms: u64) -> Lockout {
    Lockout { status_action, status_script, cures_healing: Id::NULL, delay_ms: 0, sweep_ms: 1, radius, status_ms }
}

fn strongest<'a>(sweeps: impl Iterator<Item = &'a Sweep>) -> Option<&'a Sweep> {
    sweeps.max_by(|a, b| a.device_damage.total_cmp(&b.device_damage))
}

fn lockout_sweep(member: &Member) -> Option<Sweep> {
    let player = &member.gameplay.as_ref()?.player;
    let field = player.abilities.field?;
    let (lockout, radius) = field.lockout(member.server_clock())?;
    Some(Sweep { radius, ..Sweep::new((member.conn(), field.instance), member.team, player.position.position, lockout, field.item_type()) })
}

fn shock_punch_sweep(member: &mut Member) -> Option<Sweep> {
    let now = member.server_clock();
    let (conn, team) = (member.conn(), member.team);
    let player = &mut member.gameplay.as_mut()?.player;
    let (instance, weapon, pulse) = player.abilities.take_shock_punch(now)?;
    if !player.alive() { return None; }
    let at = player.position;
    let [x, y, z] = pulse.offset;
    let (sin, cos) = at.angle.sin_cos();
    let position = [at.position[0] + x * cos + z * sin, at.position[1] + y, at.position[2] - x * sin + z * cos];
    Some(Sweep { height: Some(pulse.height), stun: Some((pulse, weapon)), device_damage: pulse.device_damage, emp: true,
        from: above(at.position, y), ..Sweep::new((conn, instance), team, position, pulse.emp, weapon) })
}

/// An EMP grenade disrupts hostile players and devices once, where it landed.
fn emp_grenade_sweep(member: &Member, grenade: &skills::Grenade, impact: Id) -> Option<Sweep> {
    let GrenadeEffect::Emp { radius, disrupt_ms, status_action, status_script, device_damage, caught_node } = grenade.effect else { return None };
    let lockout = instant(status_action, status_script, radius, disrupt_ms);
    Some(Sweep { device_damage, emp: true, report: Some((impact, caught_node)),
        ..Sweep::new((member.conn(), grenade.weapon()), member.team, grenade.position(), lockout, grenade.weapon()) })
}

/// A Spiderbot's EMP area disrupts hostile players and devices around it while it stands.
fn spiderbot_sweep(member: &Member) -> Option<Sweep> {
    let deployment = member.gameplay.as_ref()?.player.abilities.deployment?;
    let bot = deployment.spiderbot()?;
    let (controller, team) = deployment.taken_by().unwrap_or((member.conn(), member.team));
    let key = (member.conn(), deployment.instance);
    let now = member.server_clock();
    // The v1 Spiderbot shocks the soldier it jumped at once it has landed, while it rides them.
    if let Some(hunter) = deployment.hunter() {
        let victim = deployment.shocking(now).filter(|_| deployment.linked() && deployment.alive() && !deployment.expired(now))?;
        let lockout = instant(hunter.shock_action, hunter.shock_script, f32::INFINITY, hunter.shock_ms);
        let ticks = (hunter.shock_ms / hunter.shock_tick_ms).max(1) as f32;
        let shock = Shock { bot: key, source: controller, weapon: deployment.weapon(),
            tick_damage: hunter.shock_damage / ticks, tick_ms: hunter.shock_tick_ms, next_tick: 0 };
        return Some(Sweep { controller, disrupts: false, shock: Some((victim, shock)), device_damage: 0.,
            ..Sweep::new(key, team, deployment.position(), lockout, deployment.weapon()) });
    }
    if !deployment.linked() || !deployment.alive() || deployment.expired(now) || deployment.disrupted(now) { return None; }
    let lockout = instant(bot.disrupt_action, bot.disrupt_script, bot.pulse_radius, bot.disrupt_ms);
    Some(Sweep { controller, standing: true, emp: true, ..Sweep::new(key, team, deployment.position(), lockout, deployment.weapon()) })
}

/// Ends the player's disruption status, if there is one.
fn end_disruption(member: &mut Member) -> Vec<u8> {
    let Some(gameplay) = member.gameplay.as_mut() else { return Vec::new() };
    let Some(ended) = gameplay.disruption.take() else { return Vec::new() };
    gameplay.player.abilities.show_status(remote_player::Shown::StatusEnded { rule: ended.instance });
    let mut frames = events::talent_rule(member.build, LOCAL_PLAYER, ended.instance, ended.lockout.status_action, TalentRuleState::End, &member.ids);
    if let Some(graph) = ended.graph { frames.extend(skills::stop(member.build, LOCAL_PLAYER, graph, &member.ids)); }
    frames
}

/// Advances the player's disruption status; also gives the shock whose damage tick is due.
fn advance_disruption(member: &mut Member, sweeps: &[Sweep]) -> (Vec<u8>, Option<Shock>) {
    let (now, build) = (member.server_clock(), member.build);
    let gameplay = member.gameplay.as_mut().expect("a playing member");
    let Some(disruption) = gameplay.disruption.as_mut() else { return Default::default() };
    let mut due = None;
    if let Some(shock) = disruption.shock.as_mut() {
        if !gameplay.player.alive() || !sweeps.iter().any(|sweep| sweep.key == shock.bot) {
            // The shock ends with its bot (shot off the face, or its time is up).
            disruption.until = disruption.until.min(now);
        } else if now >= shock.next_tick && now < disruption.until + shock.tick_ms {
            shock.next_tick += shock.tick_ms;
            due = Some(*shock);
        }
    }
    if now >= disruption.until { return (end_disruption(member), due); }
    if disruption.graph.is_some() || build.events.talent_rule.is_none() { return (Vec::new(), due); }
    // Rule records are queued by the client, so the graph starts on the next tick.
    let graph = gameplay.player.inventory.instance();
    disruption.graph = Some(graph);
    let script = disruption.lockout.status_script;
    let mut frames = events::announce(build, &mut member.ids, &[script, graph]);
    frames.extend(skills::start_for_rule(build, LOCAL_PLAYER, script, graph, disruption.instance, &member.ids));
    (frames, due)
}

/// Applies `sweep` to the player if it reaches them now.
fn reach_player(member: &mut Member, sweep: &Sweep) -> Option<Vec<u8>> {
    let (conn, now, build, lockout) = (member.conn(), member.server_clock(), member.build, sweep.lockout);
    if !sweep.hostile(conn, member.team) || sweep.shock.is_some_and(|(victim, _)| victim != conn) { return None; }
    let gameplay = member.gameplay.as_mut()?;
    let player = &mut gameplay.player;
    if !player.alive() || !sweep.contains(player.position.position) { return None; }
    if sweep.standing {
        if !player.can_be_tech_targeted(build) { return None; }
        // Refresh once half the status is gone; a longer status of another kind covers it.
        let covered = gameplay.disruption.is_some_and(|current| if current.lockout.status_action == lockout.status_action {
            current.until > now + lockout.status_ms / 2 } else { current.until >= now + lockout.status_ms });
        if covered { return None; }
    } else {
        if gameplay.swept_by.contains(&sweep.key) { return None; }
        gameplay.swept_by.push(sweep.key);
    }
    let mut frames = Vec::new();
    if sweep.disrupts { frames.extend(player.abilities.disrupt(build, &mut player.inventory, &member.ids, now, !sweep.emp)); }
    if let Some((pulse, item)) = sweep.stun {
        let actions = std::iter::once((pulse.stun, pulse.stun_ms)).chain(pulse.stun_actions.into_iter().map(|action| {
            (SelfStatus { status_action: action.action, status_script: None,
                blocks_fire: action.blocks_fire, blocks_melee: action.blocks_melee }, action.duration_ms)
        }));
        for (kind, remaining_ms) in actions {
            let status = skills::UserStatus { kind, rule: player.inventory.instance(), item, refill_ms: 0,
                graph: None, remaining_ms, until: now + remaining_ms };
            frames.extend(status.activate(build, LOCAL_PLAYER, &mut member.ids));
            player.abilities.show_status(remote_player::Shown::Status(status));
            gameplay.combat_statuses.push(status);
        }
    }
    // A different status takes the slot: the old one ends first.
    if gameplay.disruption.is_some_and(|current| current.lockout.status_action != lockout.status_action) {
        frames.extend(end_disruption(member));
    }
    let gameplay = member.gameplay.as_mut()?;
    let shock = sweep.shock.map(|(_, shock)| Shock { next_tick: now + shock.tick_ms, ..shock });
    let (instance, state) = if let Some(disruption) = gameplay.disruption.as_mut() {
        disruption.until = now + lockout.status_ms;
        disruption.shock = shock;
        let instance = disruption.instance;
        gameplay.player.abilities.show_status(remote_player::Shown::StatusRefreshed { rule: instance, remaining_ms: lockout.status_ms });
        (instance, TalentRuleState::Refresh { remaining_ms: lockout.status_ms })
    } else {
        let instance = gameplay.player.inventory.instance();
        frames.extend(events::announce(build, &mut member.ids, &[lockout.status_action, instance]));
        gameplay.disruption = Some(Disruption { lockout, instance, graph: None, until: now + lockout.status_ms, shock });
        // Replicate the disruption status and its VFX graph (e.g. Lockout's bodypart lights through walls,
        // Spiderbot's EMP/shock visuals) to every observer.
        let observed = skills::UserStatus {
            kind: SelfStatus { status_action: lockout.status_action, status_script: Some(lockout.status_script),
                blocks_fire: false, blocks_melee: false },
            rule: instance, item: sweep.weapon, refill_ms: 0, graph: None, remaining_ms: lockout.status_ms, until: now + lockout.status_ms,
        };
        gameplay.player.abilities.show_status(remote_player::Shown::Status(observed));
        (instance, TalentRuleState::Activate { remaining_ms: lockout.status_ms })
    };
    frames.extend(events::talent_rule(build, LOCAL_PLAYER, instance, lockout.status_action, state, &member.ids));
    if sweep.disrupts { gameplay.player.abilities.lock_until(now + lockout.status_ms); }
    Some(frames)
}

impl Instance {
    /// Lockout: a sweep growing around its living or dead user disrupts each hostile player it reaches
    /// once and destroys hostile devices inside it. The status outlives the player's death.
    pub(super) fn lockout(&mut self) {
        let sweeps = self.sweeps();
        self.animate_shock_punches(&sweeps);
        let mut caught = Caught::new();
        self.stun_devices(&sweeps, &mut caught);
        self.damage_swept_deployments(&sweeps);
        self.damage_swept_wires(&sweeps);
        self.disarm_swept_gadgets(&sweeps);
        self.damage_swept_skill_objects(&sweeps);
        self.damage_swept_field_objects(&sweeps);
        self.disrupt_players(&sweeps, &mut caught);
        self.report_caught(caught);
    }

    /// Answers each EMP impact graph with the soldiers and devices its burst caught.
    fn report_caught(&mut self, mut caught: Caught) {
        while let Some(&(thrower, graph, _)) = caught.first() {
            let agents: Vec<Id> = caught.iter().filter(|entry| entry.0 == thrower && entry.1 == graph).map(|entry| entry.2).collect();
            caught.retain(|entry| entry.0 != thrower || entry.1 != graph);
            let Some(index) = self.index_of(thrower) else { continue };
            let member = &self.members[index].member;
            let frames = events::wait_for_source_agents(member.build, LOCAL_PLAYER, graph.0, graph.1, &agents, &member.ids);
            self.log.event("emp-hit", json!({"instance": self.id, "attacker": thrower, "caught": agents.len()}));
            self.members[index].send(("emp-hit", frames), &self.log);
        }
    }

    fn sweeps(&mut self) -> Vec<Sweep> {
        let pulses: Vec<(usize, skills::Grenade, Id)> = self.members.iter_mut().enumerate().flat_map(|(index, seat)| {
            let pulses = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.take_emp_pulses());
            pulses.into_iter().map(move |(grenade, impact)| (index, grenade, impact))
        }).collect();
        let mut sweeps: Vec<Sweep> = self.members.iter().filter_map(|seat| lockout_sweep(&seat.member)).collect();
        sweeps.extend(self.members.iter_mut().filter_map(|seat| shock_punch_sweep(&mut seat.member)));
        sweeps.extend(pulses.iter().filter_map(|(index, grenade, impact)| emp_grenade_sweep(&self.members[*index].member, grenade, *impact)));
        sweeps.extend(self.members.iter().filter_map(|seat| spiderbot_sweep(&seat.member)));
        let opened = self.opened_checkpoints();
        for sweep in sweeps.iter_mut().filter(|sweep| sweep.emp) {
            let Some(member) = self.index_of(sweep.controller).map(|index| &self.members[index].member) else { continue; };
            sweep.cover = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
        }
        sweeps
    }

    /// The punch's holster animation depends on how many hostile soldiers and devices its cylinder caught.
    fn animate_shock_punches(&mut self, sweeps: &[Sweep]) {
        for sweep in sweeps {
            let Some(animation) = sweep.stun.and_then(|(pulse, _)| pulse.animation) else { continue; };
            let hits: usize = self.members.iter().filter_map(|seat| {
                let (conn, team) = (seat.member.conn(), seat.member.team);
                let player = &seat.member.gameplay.as_ref()?.player;
                let soldier = player.alive() && sweep.hostile(conn, team) && sweep.contains(player.position.position);
                let device = player.abilities.deployment.is_some_and(|device| device.linked() && device.alive()
                    && sweep.hostile(device.taken_by().map_or(conn, |(by, _)| by), device.team(team)) && sweep.contains(device.position()));
                Some(usize::from(soldier) + usize::from(device))
            }).sum();
            let variant = animation.variant(hits, random_index(1 << 16) as f32 / (1 << 16) as f32);
            let Some(owner) = self.index_of(sweep.controller) else { continue; };
            let member = &mut self.members[owner].member;
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let frames = gameplay.player.abilities.answer_field(member.build, sweep.key.1, animation.node, variant, &member.ids);
            self.log.event("shock-punch-animation", json!({"instance": self.id, "conn": sweep.controller, "hits": hits, "variant": variant}));
            self.members[owner].send(("shock-punch-animation", frames), &self.log);
            self.show(owner);
        }
    }

    /// Devices an EMP disables for a while instead of damaging them.
    fn stun_devices(&mut self, sweeps: &[Sweep], caught: &mut Caught) {
        let mut stunned = Vec::new();
        for (index, seat) in self.members.iter_mut().enumerate() {
            let member = &mut seat.member;
            let now = member.server_clock();
            let conn = member.conn();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let deployment = gameplay.player.abilities.deployment.as_mut();
            gameplay.devices_swept_by.retain(|(instance, key)| deployment.as_ref().is_some_and(|d| d.instance == *instance)
                && sweeps.iter().any(|sweep| sweep.key == *key));
            let Some(device) = deployment.filter(|d| d.emp_stun() && d.landed(now) && d.alive()) else { continue; };
            let owner = device.taken_by().map_or(conn, |(by, _)| by);
            let (team, position) = (device.team(member.team), device.position());
            for sweep in sweeps.iter().filter(|sweep| sweep.disrupts_device(owner, team, position)) {
                let key = (device.instance, sweep.key);
                if !sweep.standing {
                    if gameplay.devices_swept_by.contains(&key) { continue; }
                    gameplay.devices_swept_by.push(key);
                    if sweep.emp { stunned.push((sweep.controller, index, conn, *device, sweep.weapon, sweep.report)); }
                }
                device.disrupt(now, sweep.lockout.status_ms);
            }
        }
        for (attacker, index, owner, device, weapon, report) in stunned {
            let Some(attacker) = self.index_of(attacker) else { continue };
            if let Some(graph) = report {
                // A grenade's own hit marker counts the device among the agents its graph hears of.
                let entity = self.members[attacker].member.remotes.get(&owner).and_then(|remote| remote.as_ref())
                    .and_then(|remote| remote.deployment_entity(device.instance));
                caught.extend(entity.map(|entity| (self.members[attacker].member.conn(), graph, entity)));
                continue;
            }
            self.confirm_deployment_hit(attacker, owner, device, weapon, device.position(), 0., false);
            // The marker takes a point off the health the attacker sees; the device lost none.
            self.members[index].member.gameplay.as_mut().expect("device owner").player.abilities.show_deployment_health();
            self.show(index);
        }
    }

    /// The hit marker of an EMP on a soldier it did no damage to, as a flashbang gives its thrower.
    fn confirm_emp_hit(&mut self, attacker: usize, victim: usize, weapon: Id, origin: [f32; 3]) {
        let Some(position) = self.index_of(victim).and_then(|index| self.members[index].member.gameplay.as_ref())
            .map(|gameplay| above(gameplay.player.position.position, BODY_HEIGHT)) else { return };
        let member = &mut self.members[attacker].member;
        if member.brain.is_some() { return; }
        let Some(target) = member.remotes.get(&victim).and_then(|remote| remote.as_ref()).map(|remote| remote.entity) else { return };
        let hit = damage_feedback::Hit { source: LOCAL_PLAYER, target, weapon, origin, position,
            part: crate::content::TargetPart::Body, damage: 0., health_lost: 1, killed: false };
        let frames = hit.message_with_options(member.build, &mut member.ids, damage_feedback::COMBAT_SOURCE_SKILLSCRIPT,
            damage_feedback::DAMAGE_TYPE_PHYSICAL, true);
        self.log.event("emp-hit", json!({"instance": self.id, "attacker": member.conn(), "victim": victim}));
        self.members[attacker].send(("emp-hit", frames), &self.log);
    }

    fn damage_swept_deployments(&mut self, sweeps: &[Sweep]) {
        let damaged: Vec<(usize, &Sweep)> = self.members.iter().enumerate().filter_map(|(index, seat)| {
            let now = seat.member.server_clock();
            let deployment = seat.member.gameplay.as_ref().and_then(|gameplay| gameplay.player.abilities.deployment)?;
            if !deployment.landed(now) || !deployment.alive() || deployment.emp_stun() { return None; }
            let owner = deployment.taken_by().map_or(seat.member.conn(), |(by, _)| by);
            let team = deployment.team(seat.member.team);
            Some((index, strongest(sweeps.iter().filter(|sweep| sweep.disrupts_device(owner, team, deployment.position())))?))
        }).collect();
        for (index, sweep) in damaged {
            if let Some(attacker) = self.index_of(sweep.controller) {
                self.damage_deployment(attacker, index, sweep.device_damage, sweep.weapon, None);
                continue;
            }
            self.destroy_deployment(index, sweep.device_damage, "lockout-device");
        }
    }

    /// Damages the device of `index` with nobody to credit.
    pub(super) fn destroy_deployment(&mut self, index: usize, damage: f32, label: &'static str) {
        let member = &mut self.members[index].member;
        let now = member.server_clock();
        let practice = member.gameplay.as_mut().expect("device owner");
        practice.player.abilities.damage_deployment(damage, now);
        let deployment = practice.player.abilities.deployment.expect("destroyed device");
        if deployment.linked() {
            let frames = deployment.health(member.build, practice.player.snapshot_clock(member.build, now), &member.ids);
            self.members[index].send((label, frames), &self.log);
        }
        self.show(index);
    }

    fn damage_swept_wires(&mut self, sweeps: &[Sweep]) {
        let damaged: Vec<(usize, &Sweep, Id, f32)> = self.members.iter().enumerate().flat_map(|(index, seat)| {
            let (conn, team) = (seat.member.conn(), seat.member.team);
            let Some(gameplay) = &seat.member.gameplay else { return Vec::new(); };
            gameplay.player.abilities.active_shock_wires().iter().filter_map(|wire| {
                let sweep = strongest(sweeps.iter().filter(|sweep| sweep.disrupts_device(conn, team, wire.position)))?;
                Some((index, sweep, wire.object, wire.health))
            }).collect()
        }).collect();
        for (owner, sweep, object, health) in damaged {
            if let Some(attacker) = self.index_of(sweep.controller) {
                self.count_device_damage(attacker, sweep.weapon, health.min(sweep.device_damage));
            }
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let practice = member.gameplay.as_mut().expect("wire owner");
            let (destroyed, frames) = practice.player.abilities.damage_shock_wire(member.build, object, sweep.device_damage, &member.ids, now);
            self.show_swept_device(owner, frames);
            if destroyed { self.credit_swept_device(sweep.controller, owner); }
        }
    }

    /// Hostile placed Proximity Mines and C4 charges are disarmed by EMP and Lockout without exploding.
    fn disarm_swept_gadgets(&mut self, sweeps: &[Sweep]) {
        let disarmed: Vec<(usize, usize, Id)> = self.members.iter().enumerate().flat_map(|(index, seat)| {
            let (conn, team) = (seat.member.conn(), seat.member.team);
            let Some(gameplay) = &seat.member.gameplay else { return Vec::new(); };
            let abilities = &gameplay.player.abilities;
            abilities.placed_mines().into_iter().chain(abilities.placed_c4()).filter_map(|(instance, position)| {
                let sweep = sweeps.iter().find(|sweep| sweep.disrupts_device(conn, team, position))?;
                Some((index, sweep.controller, instance))
            }).collect()
        }).collect();
        for (owner, controller, instance) in disarmed {
            let member = &mut self.members[owner].member;
            let practice = member.gameplay.as_mut().expect("placed gadget owner");
            let frames = practice.player.abilities.disarm_placed(member.build, instance, &member.ids);
            self.show_swept_device(owner, frames);
            self.credit_swept_device(controller, owner);
        }
    }

    fn show_swept_device(&mut self, owner: usize, frames: Vec<u8>) {
        if !frames.is_empty() { self.members[owner].send(("lockout-device", frames), &self.log); }
        self.show(owner);
    }

    fn credit_swept_device(&mut self, controller: usize, owner: usize) {
        let Some(attacker) = self.index_of(controller) else { return };
        let owner = self.members[owner].member.conn();
        let target = self.members[attacker].member.remotes.get(&owner).and_then(|remote| Some(remote.as_ref()?.entity));
        self.credit_score_event(attacker, score_feedback::Kind::Destroyed(DestroyedScore::SkillDestroyed),
            Some(super::super::abilities::ChargeEvent::SkillDestroyed), target, None, "device-destroyed");
    }

    /// Hostile equipped skill objects (Aegis dome) take EMP damage from EMP pulses; Lockout cancels them outright.
    fn damage_swept_skill_objects(&mut self, sweeps: &[Sweep]) {
        let damaged: Vec<(usize, &Sweep)> = self.members.iter().enumerate().filter_map(|(index, seat)| {
            let (conn, team) = (seat.member.conn(), seat.member.team);
            let player = &seat.member.gameplay.as_ref()?.player;
            if !player.alive() || player.abilities.equipped.and_then(|s| s.object()).is_none() { return None; }
            Some((index, strongest(sweeps.iter().filter(|sweep| sweep.emp && !sweep.standing
                && sweep.disrupts_device(conn, team, player.position.position)))?))
        }).collect();
        for (owner, sweep) in damaged {
            if let Some(attacker) = self.index_of(sweep.controller) {
                self.damage_skill_object(attacker, owner, sweep.device_damage, sweep.weapon, None);
            }
        }
    }

    /// A hostile field object (Drone Swarm's spike) is EMP-immune; each EMP deals its authored damage once,
    /// and Lockout breaks it.
    fn damage_swept_field_objects(&mut self, sweeps: &[Sweep]) {
        let mut damaged = Vec::new();
        for (index, seat) in self.members.iter_mut().enumerate() {
            let (conn, team) = (seat.member.conn(), seat.member.team);
            let Some(gameplay) = seat.member.gameplay.as_mut() else { continue; };
            let field = gameplay.player.abilities.field.filter(|field| field.object().is_some());
            gameplay.field_objects_swept_by.retain(|(instance, key)| field.is_some_and(|field| field.instance == *instance)
                && sweeps.iter().any(|sweep| sweep.key == *key));
            let Some((field, object)) = field.and_then(|field| Some((field, field.object()?))) else { continue; };
            for sweep in sweeps.iter().filter(|sweep| sweep.disrupts_device(conn, team, object.position)) {
                let key = (field.instance, sweep.key);
                if gameplay.field_objects_swept_by.contains(&key) { continue; }
                gameplay.field_objects_swept_by.push(key);
                let damage = object.kind.emp_damage.filter(|_| sweep.emp).map_or(f32::MAX, f32::from);
                damaged.push((sweep, index, damage));
            }
        }
        for (sweep, owner, damage) in damaged {
            self.damage_field_object(self.index_of(sweep.controller), owner, damage, sweep.weapon, None);
        }
    }

    fn disrupt_players(&mut self, sweeps: &[Sweep], caught: &mut Caught) {
        let mut shocks = Vec::new();
        let mut applied = Vec::new();
        let mut changed = Vec::new();
        for (index, seat) in self.members.iter_mut().enumerate() {
            let member = &mut seat.member;
            let conn = member.conn();
            if member.gameplay.is_none() { continue; }
            let had = member.gameplay.as_ref().expect("a playing member").disruption.map(|d| (d.instance, d.until));
            let (mut frames, shock) = advance_disruption(member, sweeps);
            shocks.extend(shock.map(|shock| (shock, conn)));
            member.gameplay.as_mut().expect("a playing member").swept_by.retain(|key| sweeps.iter().any(|sweep| sweep.key == *key));
            for sweep in sweeps {
                let Some(reached) = reach_player(member, sweep) else { continue };
                frames.extend(reached);
                applied.push((sweep.controller, sweep.weapon, conn, (sweep.emp && !sweep.standing).then_some((sweep.position, sweep.report))));
                self.log.event("lockout-reached", json!({"instance": self.id, "source": sweep.key.0, "victim": conn}));
            }
            let now_state = member.gameplay.as_ref().expect("a playing member").disruption.map(|d| (d.instance, d.until));
            if had != now_state { changed.push(index); }
            if !frames.is_empty() { seat.send(("lockout", frames), &self.log); }
        }
        for index in changed { self.show(index); }
        for (controller, weapon, victim, burst) in applied {
            if let Some(index) = self.index_of(controller) {
                match burst {
                    Some((_, Some(graph))) => {
                        let entity = self.members[index].member.remotes.get(&victim).and_then(|remote| remote.as_ref()).map(|remote| remote.entity);
                        caught.extend(entity.map(|entity| (controller, graph, entity)));
                    }
                    Some((origin, None)) => self.confirm_emp_hit(index, victim, weapon, origin),
                    None => {}
                }
                let member = &mut self.members[index].member;
                member.badges.swept(member.server_clock(), victim, weapon);
            }
            let stat = match progression::damage_source(weapon) {
                progression::DamageSource::Gadget => progression::challenge_stat::DEVICE_STATUSES,
                _ if progression::is_skill(weapon, progression::skill_item::SPIDERBOT) => progression::challenge_stat::SPIDERBOT_EFFECTS,
                _ => continue,
            };
            if let Some(index) = self.index_of(controller) { self.members[index].member.count_stat(stat, 1); }
        }
        // The shock's damage ticks (`ApplyDamageOrHealing` of the skill020 rule).
        for (shock, victim) in shocks {
            let (Some(source), Some(victim)) = (self.index_of(shock.source), self.index_of(victim)) else { continue };
            let at = self.members[victim].member.gameplay.as_ref().expect("a shocked player").player.position.position;
            self.damage_player(source, victim, shock.weapon, PlayerHit { origin: at, impact: above(at, BODY_HEIGHT),
                part: TargetPart::Body, amount: shock.tick_damage, rewind: 0, melee: false, hard_headed: false });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walls_stop_an_emp_but_low_cover_does_not() {
        let wall = |height: f32| {
            let solid = collision::Blocks { sight: true, shots: true };
            let corners = [[5., 0., -10.], [5., height, -10.], [5., height, 10.], [5., 0., 10.]];
            Collision::new([([corners[0], corners[1], corners[2]], solid), ([corners[0], corners[2], corners[3]], solid)])
        };
        let mut sweep = Sweep::new((1, Id::NULL), None, [0.; 3], instant(Id::NULL, Id::NULL, 10., 1), Id::NULL);
        sweep.cover = Some(wall(3.));
        assert!(!sweep.contains([8., 0., 0.]), "behind the wall");
        assert!(sweep.contains([0., 0., 8.]), "on the burst's side");
        sweep.cover = Some(wall(0.5));
        assert!(sweep.contains([8., 0., 0.]), "over low cover");
    }
}
