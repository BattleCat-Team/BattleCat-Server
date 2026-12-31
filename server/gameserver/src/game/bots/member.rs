//! A bot as a member of its match: what it perceives, what it can use, and its actions as a client's events.

use super::*;
use super::super::agent_state;
use super::super::player::Player;
use super::super::world::LOCAL_PLAYER;
use crate::build::SpawnZone;

/// What surrounds the bots of a team this tick.
#[derive(Clone, Copy, Default)]
pub(in crate::game) struct Scene<'a> {
    pub others: &'a [Snapshot],
    pub barriers: &'a [super::super::skills::Deployment],
    pub devices: &'a [DeviceSnapshot],
    pub forbidden_zones: &'a [SpawnZone],
    pub spawn_barriers: &'a [SpawnZone],
    pub cover: &'a [SpawnZone],
    pub collision: Option<&'a Collision>,
    /// Whether the bot may already move while the match prepares.
    pub prep_move: bool,
}

/// How far, and how far aside in degrees, a bot looks for an enemy, and how near it notices one on any side.
fn sight(tier: Difficulty, cloaked: bool) -> (f32, f32, f32) {
    match tier {
        _ if !cloaked => (85., 75., 6.5),
        Difficulty::Weak => (0., 70., 0.),
        Difficulty::Medium => (14., 70., 0.),
        Difficulty::Strong => (22., 70., 4.),
    }
}

fn blocks_fire(gameplay: &super::super::gameplay::Gameplay, now: u64) -> bool {
    gameplay.combat_statuses.iter().chain(gameplay.player.abilities.status.as_ref()).any(|status| now < status.until && status.kind.blocks_fire)
}

/// The ultimate or ability weapon the bot can fire now.
fn skill_weapon(build: &Build, player: &Player, now: u64) -> Option<brain::SkillWeapon> {
    let skill = player.abilities.equipped.filter(|skill| skill.can_fire(now, 0.))?;
    let (item, item_type) = player.inventory.skill_items()?.into_iter().find(|(item, _)| *item == skill.item)?;
    let (ammo, _) = player.inventory.weapon(item)?;
    let (projectile, flame, combat) = (skill.projectile(), skill.flame(), build.combat.weapons.get(&item_type));
    let health_ammo = skill.health_ammo().is_some();
    let hitscan = projectile.is_none() && flame.is_none() && !health_ammo && combat.is_some();
    if ammo.clip <= 0 && !(hitscan && ammo.reserve > 0) { return None; }
    let capacity = content::get().ammo(item_type).map_or(ammo.clip.max(1), |ammo| ammo.clip);
    let reload_ms = combat.map_or(1630, |weapon| weapon.empty_reload_ms.or(weapon.reload_ms).unwrap_or(1630).max(1000));
    let interval_ms = if let Some(projectile) = projectile {
        projectile.interval_ms
    } else if let Some(flame) = flame {
        flame.tick_ms
    } else {
        (60_000. / combat?.rpm).ceil() as u64
    };
    Some(brain::SkillWeapon { item, item_type, clip: ammo.clip, reserve: ammo.reserve, capacity, reload_ms, projectile, flame, health_ammo, hitscan, interval_ms })
}

fn kit(build: &Build, gameplay: &super::super::gameplay::Gameplay, now: u64) -> brain::BotKit {
    let player = &gameplay.player;
    let (abilities, inventory) = (&player.abilities, &player.inventory);
    let no_fire = blocks_fire(gameplay, now);
    let can_use_skill = !no_fire && !abilities.locked(now);
    let flash_sidearm = abilities.flash_shield_active(now) && inventory.sidearm_weapon().is_some();
    let held_shield = abilities.shield_part().is_some();
    brain::BotKit {
        ability: abilities.ability_ready(build, inventory, now),
        ultimate: abilities.ultimate_ready(build, inventory, now),
        gadget: inventory.gadget_item().filter(|&(_, item_type, clip)| {
            clip > 0 && build.ability_mechanics.contains(&item_type) && content::get().ability(item_type).and_then(|gadget| gadget.mechanic).is_some()
        }).map(|(item, item_type, _)| (item, item_type)),
        purifier: abilities.purifier_weapon(inventory),
        area_weapon: abilities.equipped.filter(|skill| can_use_skill && !skill.expired(now)).and_then(|skill| {
            let (_, item_type) = inventory.skill_items()?.into_iter().find(|(item, _)| *item == skill.item)?;
            Some((item_type, *build.area_weapons.get(&item_type)?))
        }),
        cloaked: abilities.is_cloaked(now),
        sonar_active: abilities.equipped.is_some_and(|skill| skill.detection().is_some()),
        blocks_fire: gameplay.is_blinded(now) || (abilities.blocks_gun_fire(now) && !flash_sidearm) || no_fire,
        speed_scale: abilities.bot_speed_scale(now),
        holsters_primary: abilities.holsters_primary(now),
        skill_weapon: can_use_skill.then(|| skill_weapon(build, player, now)).flatten(),
        stow_idle_skill: abilities.equipped.is_some_and(|skill| skill.waiting_for_first_shot() || skill.ability_cooldown().is_some()),
        held_shield,
        blitz_shield: abilities.blitz_shield_active(),
        melee: build.combat.melee.and_then(|melee| {
            let special = !abilities.holsters_primary(now) && player.melee_special_damage().is_some();
            (held_shield || special).then_some((melee, special))
        }),
        flash_shield: abilities.flash_shield.filter(|shield| !shield.expired(now)).map(|shield| brain::FlashKit {
            instance: shield.instance, flash: shield.config.flash, can_flash: shield.can_trigger_flash(now) }),
        teleport: abilities.teleport(now),
    }
}

/// The weapon in the bot's hands. A raised Flash Shield holds its 93R; the selected weapon comes back when it ends.
pub(in crate::game) fn held_weapon<'a>(build: &'a Build, player: &Player, now: u64) -> Option<brain::Held<'a>> {
    let held = player.abilities.flash_shield_active(now).then(|| player.inventory.sidearm_weapon()).flatten()
        .or_else(|| player.inventory.held_weapon())?;
    let mut bonus = player.inventory.weapon(held.item).map(|(_, bonus)| bonus).unwrap_or_default();
    bonus.add(player.weapon_bonus(build));
    Some(brain::Held { item: held.item, item_type: held.item_type, clip: held.ammo.clip, reserve: held.ammo.reserve, capacity: held.capacity,
        combat: build.combat.weapons.get(&held.item_type)?, bonus })
}

/// The event a client sends for a command; None for one this build's client does not have.
fn command_event(build: &Build, command: brain::BotCommand) -> Option<ClientEvent> {
    use brain::BotCommand::*;
    let events = &build.events;
    let report = events.health_snapshot;
    let (opcode, body) = match command {
        Aim(aiming) => (report, agent_state::aim_report(LOCAL_PLAYER, aiming)),
        Windup { previous, current } => (report, agent_state::windup_report(LOCAL_PLAYER, previous, current)),
        MeleeSwing(swinging) => (report, agent_state::melee_report(build, LOCAL_PLAYER, swinging)),
        NodeFinished { instance, node } => (events.skill_node_finished?, record::node_finished(instance, node)),
        SkillStart { scripts, instance, flags } => (events.skill_start, record::skill_start(scripts, instance, flags)),
        SkillStartPlaced { scripts, instance, flags, weapon, position: [x, y, z], facing: [fx, _, fz] } => {
            let text = format!(
                "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
                HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, HitSurfaceNormal = 0 1 0, ThrowId = 0, \
                TimeLeftMS = 0, TrajectoryDirectionOnEnd = {fx} 0 {fz}, \
                Transform = {{ {fz} 0 {fx} {x}, 0 1 0 {y}, {nfx} 0 {fz} {z}, 0 0 0 1, }}, Type = \"Quick\", \
                WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
                myInitialOrientation = 0 0 0, myOvercooked = false, myTimedOut = false, }}",
                weapon.to_guid(), nfx = -fx);
            let argument = super::super::skills::Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text };
            (events.skill_start, record::skill_start_with_args(scripts, instance, flags, vec![argument]))
        }
        SkillRound { script, instance, weapon, origin, direction } => {
            let argument = super::super::skills::ballistic::deploy_info(weapon, origin, direction);
            (events.skill_start, record::skill_start_with_args([script, Id::NULL, Id::NULL], instance, 1, vec![argument]))
        }
        Melee { target, direction, special } => {
            let mut w = crate::wire::Writer::default();
            w.raw_id(target);
            for axis in direction { w.float(axis); }
            w.byte(if special { 2 } else { 1 });
            (events.melee_push?, w.into_bytes())
        }
        ContinuousFire { weapon, firing, direction } => (events.continuous_fire?, record::continuous_fire(weapon, firing, direction)),
        ValidateTargets { instance, node, entity, position, camera } =>
            (events.validate_targets?, record::validate_targets(instance, node, entity, position, camera)),
    };
    Some(client_event(AGENT_STREAM, opcode, body))
}

fn client_event(stream_type: u16, opcode: u16, body: Vec<u8>) -> ClientEvent {
    ClientEvent { stream_type, frame: crate::wire::message(opcode, &body), message: Message { opcode, control: false, body } }
}

impl Member {
    /// Advances the bot's spawn steps and writes its input since the previous tick; none when it sends nothing.
    /// `in_sight` tells whether map collision and smoke leave a line of sight from a standing soldier's feet position to
    /// another's, whose body has the given share of a standing one's height.
    pub(in crate::game) fn bot_input(&mut self, scene: Scene, in_sight: impl Fn([f32; 3], [f32; 3], f32) -> bool, roam: &mut Roam) -> Vec<ClientEvent> {
        let Some(mut brain) = self.brain.take() else { return Vec::new() };
        let events = self.think(&mut brain, scene, in_sight, roam);
        self.brain = Some(brain);
        events
    }

    fn think(&mut self, brain: &mut Brain, scene: Scene, in_sight: impl Fn([f32; 3], [f32; 3], f32) -> bool, roam: &mut Roam) -> Vec<ClientEvent> {
        let (build, now, team, conn) = (self.build, self.server_clock(), self.team, self.conn);
        let Some(gameplay) = self.gameplay.as_mut() else { return Vec::new() };
        // A bot's client would finish each placement and spawn as soon as the server asks.
        gameplay.on_teleport_finished();
        gameplay.on_spawn_completed(build, &self.ids);
        if gameplay.dead() { gameplay.respawn_requested = true; }
        let (plan, Some(gameplay)) = (self.match_plan(), self.gameplay.as_ref()) else { return Vec::new() };
        let player = &gameplay.player;
        let correction = player.position_correction.or_else(|| brain.missed_placement(player.origin).then_some(player.position));
        let position = correction.map_or(player.position.position, |spawn| spawn.position);
        let mut attackers: Vec<_> = player.attackers.iter().filter(|attacker| now <= attacker.at + ATTACKED_MS).collect();
        attackers.sort_by_key(|attacker| std::cmp::Reverse(attacker.at));
        let attackers: Vec<usize> = attackers.iter().map(|attacker| attacker.conn).collect();
        let kit = kit(build, gameplay, now);
        let can_see = !gameplay.is_blinded(now) && player.alive();
        if !can_see { brain.clear_sight_cache(); }
        let spares_players = brain.drilling();
        let (bystanders, enemies): (Vec<Soldier>, Vec<Soldier>) = scene.others.iter().filter(|other| other.team.is_some() && other.team != team)
            .map(|other| Soldier {
            conn: other.conn,
            player: other.player,
            entity: self.remotes.get(&other.conn).and_then(Option::as_ref).map(|remote| remote.entity),
            position: other.position,
            heading: other.heading,
            alive: other.alive,
            crouched: other.crouched,
            shield_part: other.shield_part,
            aegis: other.aegis,
            in_sight: can_see && other.alive && sees(brain, (conn, now), position, other, &attackers, kit.sonar_active, &in_sight),
            cloaked: other.cloaked && !other.revealed && !kit.sonar_active,
        }).partition(|soldier| soldier.player && spares_players);
        let allies = || scene.others.iter().filter(|other| other.alive && other.team.is_some() && other.team == team && other.conn != conn);
        let hostile_devices = scene.devices.iter().filter(|device| device.team.is_some() && device.team != team)
            .map(|device| brain::HostileDevice {
                entity: self.remotes.get(&device.owner_conn).and_then(Option::as_ref).and_then(|remote| remote.deployment_entity(device.instance)),
                position: device.position,
                aim: device.aim,
                threatening: device.pursuing == Some(conn) || attackers.contains(&device.controller_conn),
            }).collect();
        let max_health = player.applied.and_then(|applied| build.faction_max_health.get(&applied.faction).copied()).unwrap_or(100) as f32;
        let me = brain::Me { conn, team, now, alive: player.alive(),
            active: (gameplay.spawned() && gameplay.match_started) || (scene.prep_move && gameplay.placed()),
            incarnation: player.incarnation, teleported: correction.is_some(), spawn: correction.unwrap_or(player.position),
            origin: correction.map_or(player.origin, |spawn| spawn.position), weapon: held_weapon(build, player, now), attackers,
            health_ratio: (player.health / max_health.max(1.)).clamp(0., 2.), kit,
            hurt_allies: allies().filter(|other| other.health_ratio < 0.75).map(|other| (other.position, other.health_ratio)).collect(),
            hostile_devices };
        let allies: Vec<[f32; 3]> = allies().map(|other| other.position).collect();
        let world = brain::World { enemies: &enemies, bystanders: &bystanders, allies: &allies, barriers: scene.barriers, forbidden_zones: scene.forbidden_zones,
            spawn_barriers: scene.spawn_barriers, cover: scene.cover, collision: scene.collision,
            navigation: plan.map_or_else(|| super::super::navigation::for_practice(build), |plan| super::super::navigation::for_map(build, plan.map)) };
        let records = brain.think(&me, &world, roam);
        if let Some(stuck) = brain.take_stuck(now) {
            self.log.event("bot-stuck", serde_json::json!({"conn": conn, "map": plan.map(|plan| &plan.map.key), "mode": plan.map(|plan| &plan.mode.key), "team": team,
                "position": stuck.position, "role": stuck.role, "reason": stuck.hindrance.kind,
                "towards": stuck.hindrance.towards, "count": stuck.hindrance.count}));
        }
        self.log_uses(&me.kit, &records, brain);
        // The server reads the aiming flag when it applies a round, so the report precedes the input that fires it.
        let (reports, commands): (Vec<_>, Vec<_>) = brain.take_commands().into_iter()
            .partition(|command| matches!(command, brain::BotCommand::Aim(_) | brain::BotCommand::Windup { .. }));
        let mut events: Vec<_> = reports.into_iter().filter_map(|command| command_event(build, command)).collect();
        if me.teleported { brain.last_record = None; }
        if !records.is_empty() {
            events.push(client_event(INPUT_STREAM, build.events.input_batch, record::batch_delta(build, &records, &player.inventory, &mut brain.last_record)));
        }
        // Observers animate a reload only from the agent report that starts it.
        if let Some((clip, reserve)) = brain.take_reload_started() {
            events.push(client_event(AGENT_STREAM, build.events.health_snapshot, agent_state::reload_report(LOCAL_PLAYER, clip, reserve)));
        }
        events.extend(commands.into_iter().filter_map(|command| command_event(build, command)));
        events
    }

    fn log_uses(&self, kit: &brain::BotKit, records: &[record::Record], brain: &Brain) {
        let item_type = |item: Id| [kit.ability, kit.ultimate, kit.gadget].into_iter().flatten()
            .find(|&(owned, _)| owned == item).map(|(_, item_type)| item_type.to_guid());
        for action in records.iter().flat_map(|record| &record.actions) {
            if let record::Action::Throw(throw) = action {
                self.log.event("bot-use", serde_json::json!({"conn": self.conn, "throw": item_type(throw.item), "landing": throw.landing}));
            }
        }
        for command in brain.peek_commands() {
            if let brain::BotCommand::SkillStart { scripts: [script, ..], .. } = command {
                self.log.event("bot-use", serde_json::json!({"conn": self.conn, "skill": script.to_guid()}));
            }
        }
    }
}

/// Whether the bot at `position` has the living enemy `other` in sight.
fn sees(brain: &mut Brain, (conn, now): (usize, u64), position: [f32; 3], other: &Snapshot, attackers: &[usize], sonar: bool,
    in_sight: impl Fn([f32; 3], [f32; 3], f32) -> bool) -> bool {
    let [dx, dy, dz]: [f32; 3] = std::array::from_fn(|axis| other.position[axis] - position[axis]);
    let (range_squared, ground_squared) = (dx * dx + dy * dy + dz * dz, dx * dx + dz * dz);
    let cloaked = other.cloaked && !other.revealed && !sonar;
    let tracked = attackers.contains(&other.conn) || !cloaked && (sonar || brain.target_conn() == Some(other.conn));
    let (range, cone, near) = sight(brain.tier(), cloaked);
    if range_squared > range * range { return false; }
    let aside = || (dx.atan2(dz) - brain.heading() + std::f32::consts::PI).rem_euclid(std::f32::consts::TAU) - std::f32::consts::PI;
    if !tracked && ground_squared > near * near && aside().abs() > cone * std::f32::consts::PI / 180. { return false; }
    let ttl_ms = if tracked || range_squared <= 12. * 12. { 50 } else { 100 };
    brain.cached_sight(other.conn, now + (conn as u64 % 3) * 33, ttl_ms, || in_sight(position, other.position, brain::body_scale(other.crouched)))
}
