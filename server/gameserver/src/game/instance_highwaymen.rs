use super::*;
use super::super::skills::ballistic::{distance, soldier};

impl Instance {
    pub(super) fn turrets(&mut self) {
        let opened = self.opened_checkpoints();
        for owner in 0..self.members.len() {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let owner_side = (member.conn(), member.team);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(deployment) = gameplay.player.abilities.deployment.as_mut() else { continue; };
            let Some(turret) = deployment.standing_turret(now) else { continue; };
            let (conn, team) = deployment.taken_by().unwrap_or(owner_side);
            let origin = deployment.muzzle();
            let weapon = deployment.weapon();
            let Some(source) = self.members.iter().position(|seat| seat.member.conn() == conn) else { continue; };
            let member = &self.members[owner].member;
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let target = self.members.iter().enumerate().filter_map(|(index, seat)| {
                if team.is_none() || seat.member.team.is_none() || team == seat.member.team { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                if !player.alive() || !player.can_be_tech_targeted(member.build) { return None; }
                // Aim at the first body height in clear sight and line of fire: a low sight-only surface
                // in front of the body must not hide a soldier whose head stands in the open.
                let map = collision?;
                let impact = [BODY_HEIGHT, EYE_HEIGHT, 0.6].into_iter().map(|height| above(player.position.position, height))
                    .find(|&point| !map.blocked(origin, point, Query::Sight) && !map.blocked(origin, point, Query::Shot))?;
                let range = distance(origin, impact);
                (range <= turret.range).then_some((index, impact, range))
            }).min_by(|a, b| a.2.total_cmp(&b.2));
            let tracked = target.map(|(index, point, _)| (self.members[index].member.conn(), point));
            let target_entity = target.and_then(|(index, _, _)| {
                let target = &self.members[index].member;
                let entity = self.members[owner].member.remotes.get(&target.conn())?.as_ref()?.entity;
                Some((entity, target.gameplay.as_ref()?.player.position.position))
            });
            let member = &mut self.members[owner].member;
            let abilities = &mut member.gameplay.as_mut().expect("turret owner").player.abilities;
            let deployment_copy = abilities.deployment.expect("standing turret");
            let entity = deployment_copy.entity;
            let (aim, ray) = abilities.track_turret(turret, tracked, target_entity, now);
            let mut frames = super::super::npc::turret_aim(member.build, &member.ids, entity, LOCAL_PLAYER, aim);
            if turret.weapon_item.is_some() {
                let firing = ray.is_some();
                let deployment = abilities.deployment.as_mut().expect("standing turret");
                if deployment.set_turret_firing(firing) {
                    let snapshot = *deployment;
                    frames.extend(super::super::npc::turret_firing(member.build, &member.ids, entity, firing));
                    abilities.show_status(super::super::remote_player::Shown::DeploymentFiring(snapshot, firing));
                }
            }
            self.members[owner].send(("turret-aim", frames), &self.log);
            let Some(deployment) = self.members[owner].member.gameplay.as_mut().and_then(|g| g.player.abilities.deployment.as_mut()) else { continue; };
            let Some(end) = ray.filter(|_| deployment.take_turret_shot(now)) else { continue; };
            if collision.is_some_and(|map| map.blocked(origin, end, Query::Shot)) { continue; }
            // A hostile blocking device (Mag Barrier) stops the round before the soldier behind it.
            let barrier = self.members.iter().enumerate().filter_map(|(index, seat)| {
                let device = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
                if index == owner || !device.blocking() || device.team(seat.member.team).is_none_or(|device_team| Some(device_team) == team) { return None; }
                device.hit_segment(origin, end).map(|(fraction, distance)| (index, fraction, distance))
            }).min_by(|a, b| a.1.total_cmp(&b.1));
            let soldier_hit = target.and_then(|(victim, impact, range)| {
                soldier(origin, end, self.members[victim].member.gameplay.as_ref().expect("target").player.position.position, super::super::skills::turret::BODY_MARGIN)
                    .map(|fraction| (victim, impact, range, fraction))
            });
            match (barrier, soldier_hit) {
                (Some((index, fraction, distance)), hit) if hit.is_none_or(|(.., soldier_fraction)| fraction < soldier_fraction) =>
                    self.damage_deployment(source, index, turret.damage_at(distance), weapon),
                (_, Some((victim, impact, range, _))) => self.damage_player(source, victim, weapon, PlayerHit {
                    origin, impact, part: TargetPart::Body, amount: turret.damage_at(range), rewind: 0, melee: false, hard_headed: false }),
                _ => {}
            }
        }
    }

    pub(super) fn ballistic_weapons(&mut self) {
        let opened = self.opened_checkpoints();
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let (now, team) = (member.server_clock(), member.team);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let flights = std::mem::take(&mut gameplay.player.abilities.projectiles);
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let build = member.build;
            let mut active = Vec::new();
            for mut flight in flights {
                let blast = build.blasts.contains_key(&flight.weapon);
                let mut finished = false;
                while flight.stepped < now && !flight.expired(flight.stepped) && !finished {
                    let from = flight.position;
                    let to = flight.advance(now);
                    let wall = collision.and_then(|map| map.contact(from, to, Query::Shot));
                    let end = wall.map_or(to, |(point, _)| point);
                    if blast && self.ads_catch_segment(source, from, end, collision) {
                        finished = true;
                        break;
                    }
                    let length = distance(from, end);
                    let mut contacts: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
                        if index == source || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
                        let player = &seat.member.gameplay.as_ref()?.player;
                        if !player.alive() || flight.hit.contains(&(seat.member.conn(), player.incarnation)) { return None; }
                        soldier(from, end, player.position.position, flight.config.radius)
                            .map(|fraction| (index, seat.member.conn(), player.incarnation, fraction))
                    }).collect();
                    contacts.sort_by(|a, b| a.3.total_cmp(&b.3));
                    for (victim, conn, life, fraction) in contacts {
                        let impact = std::array::from_fn(|i| from[i] + (end[i] - from[i]) * fraction);
                        flight.position = impact;
                        flight.hit.push((conn, life));
                        self.damage_player(source, victim, flight.weapon, PlayerHit { origin: flight.origin, impact,
                            part: TargetPart::Body, amount: flight.damage(), rewind: 0, melee: false, hard_headed: false });
                        if blast {
                            if flight.armed() { self.projectile_blast(source, &flight, Some(victim), collision); }
                            finished = true;
                            break;
                        }
                    }
                    if finished { break; }
                    flight.position = end;
                    if let Some((point, normal)) = wall {
                        if blast && flight.armed() { self.projectile_blast(source, &flight, None, collision); }
                        finished = !flight.bounce(point, normal);
                    } else if length == 0. { finished = true; }
                }
                if !finished && !flight.expired(now) { active.push(flight); }
            }
            self.members[source].member.gameplay.as_mut().expect("flight owner").player.abilities.projectiles = active;
        }
    }

    fn projectile_blast(&mut self, source: usize, flight: &super::super::skills::ballistic::Flight,
        direct: Option<usize>, collision: Option<&Collision>) {
        let blast = self.members[source].member.build.blasts[&flight.weapon];
        let source_conn = self.members[source].member.conn();
        if flight.config.round_scripts[1] != Id::NULL {
            let member = &mut self.members[source].member;
            let player = &mut member.gameplay.as_mut().expect("flight owner").player;
            let instance = player.inventory.instance();
            let frames = flight.impact_start(member.build, &mut member.ids, LOCAL_PLAYER, instance);
            self.members[source].send(("projectile-impact", frames), &self.log);
            // Observers need the impact graph too so they see and hear M79 explosions fired by bots or other players.
            for index in 0..self.members.len() {
                if index == source { continue; }
                let observer = &mut self.members[index].member;
                if !observer.ready { continue; }
                let Some(entity) = observer.remotes.get(&source_conn).and_then(Option::as_ref).map(|remote| remote.entity) else { continue; };
                let Some(gameplay) = observer.gameplay.as_mut() else { continue; };
                let instance = gameplay.player.inventory.instance();
                let frames = flight.impact_start(observer.build, &mut observer.ids, entity, instance);
                self.members[index].send(("projectile-impact", frames), &self.log);
            }
        }
        self.explode(source, flight.weapon, flight.position, blast, direct, None, collision);
    }

    /// Ground grenades whose fuse ended explode at their landing point.
    /// Accepts a sticky grenade's reported hit when it names a living soldier, as the thrower sees them, within
    /// `STICK_DISTANCE` of the hit; otherwise the grenade lands where its client predicted.
    pub(super) fn stuck_grenades(&mut self) {
        let opened = self.opened_checkpoints();
        const STICK_DISTANCE: f32 = 2.;
        for thrower in 0..self.members.len() {
            let Some(hits) = self.members[thrower].member.gameplay.as_ref().map(|gameplay| gameplay.player.abilities.pending_hits()) else { continue };
            for (index, grenade) in hits {
                let stuck = grenade.stuck.expect("pending hit");
                let member = &self.members[thrower].member;
                let direct = grenade.direct_damage();
                let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
                if let Some(direct) = direct {
                    let range = distance(grenade.origin, stuck.position);
                    let position_at = |time| super::super::skills::ballistic::throw_position(grenade.origin, grenade.direction, direct.speed, direct.mass, time);
                    let steps = stuck.flight_ms.div_ceil(25).max(1);
                    let now = member.server_clock();
                    if range > direct.range || stuck.flight_ms > now.saturating_sub(grenade.launch_at()) + REWIND_LIMIT_MS
                        || distance(position_at(stuck.flight_ms), stuck.position) > 1.
                        || collision.is_some_and(|map| (0..steps).any(|step| {
                        let from = position_at(stuck.flight_ms * step / steps);
                        let to = if step + 1 == steps { stuck.position } else { position_at(stuck.flight_ms * (step + 1) / steps) };
                        map.blocked(from, to, Query::Shot)
                    })) {
                        self.members[thrower].member.gameplay.as_mut().unwrap().player.abilities.resolve_hit(index, None, now);
                        continue;
                    }
                }
                if let Some(direct) = direct {
                    let device = self.members.iter().enumerate().find_map(|(owner, seat)| {
                        let deployment = seat.member.gameplay.as_ref()?.player.abilities.deployment?;
                        let team = member.team?;
                        if deployment.team(seat.member.team).is_none_or(|side| side == team) { return None; }
                        let entity = member.remotes.get(&seat.member.conn())?.as_ref()?.deployment_entity(deployment.instance)?;
                        if entity != stuck.entity { return None; }
                        // Match the final arc segment to the device's authored panels, allowing the
                        // same impact-position tolerance as the soldier check.
                        let from = super::super::skills::ballistic::throw_position(grenade.origin, grenade.direction,
                            direct.speed, direct.mass, stuck.flight_ms.saturating_sub(25));
                        let length = distance(from, stuck.position);
                        if length == 0. { return None; }
                        let end = std::array::from_fn(|axis| stuck.position[axis] + (stuck.position[axis] - from[axis]) * (0.85 / length));
                        let (_, travel) = deployment.hit_segment(from, end)?;
                        ((travel - length).abs() <= 0.85).then_some(owner)
                    });
                    if let Some(owner) = device {
                        let now = self.members[thrower].member.server_clock();
                        self.members[thrower].member.gameplay.as_mut().unwrap().player.abilities.resolve_hit(index, None, now);
                        self.damage_deployment(thrower, owner, direct.damage, grenade.weapon());
                        continue;
                    }
                }
                let victim = member.remotes.iter().find(|(_, remote)| remote.as_ref().is_some_and(|remote| remote.entity == stuck.entity)).map(|(&conn, _)| conn)
                    .and_then(|conn| self.members.iter().position(|seat| seat.member.conn() == conn))
                    .and_then(|victim| {
                        let player = &self.members[victim].member.gameplay.as_ref()?.player;
                        let feet = player.position.position;
                        let nearest = [feet[0], stuck.position[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
                        let matches = if direct.is_some() {
                            player.positions(self.members[victim].member.server_clock()).any(|(age, feet)| {
                                let nearest = [feet[0], stuck.position[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
                                age <= REWIND_LIMIT_MS && distance(stuck.position, nearest) <= 0.85
                            })
                        } else { distance(stuck.position, nearest) <= STICK_DISTANCE };
                        (player.alive() && (direct.is_none() || member.team.is_some() && self.members[victim].member.team.is_some_and(|team| Some(team) != member.team))
                            && matches)
                            .then_some((self.members[victim].member.conn(), feet))
                    });
                let now = self.members[thrower].member.server_clock();
                let gameplay = self.members[thrower].member.gameplay.as_mut().expect("checked above");
                gameplay.player.abilities.resolve_hit(index, victim, now);
                self.log.event("sticky-hit", json!({"instance": self.id, "thrower": thrower, "victim": victim.map(|(victim, _)| victim)}));
            }
        }
    }

    pub(super) fn grenade_blasts(&mut self) {
        let opened = self.opened_checkpoints();
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let build = member.build;
            let collision = member.match_plan().and_then(|plan| collision::for_map(build, plan.map, opened));
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            for grenade in gameplay.player.abilities.take_detonated() {
                let weapon = grenade.weapon();
                if let Some(direct) = grenade.direct_damage() {
                    if let Some((victim, _)) = grenade.stuck.and_then(|hit| hit.victim)
                        && let Some(victim) = self.members.iter().position(|seat| seat.member.conn() == victim)
                        && self.members[victim].member.gameplay.as_ref().is_some_and(|gameplay| gameplay.player.alive()) {
                        self.damage_player(source, victim, weapon, PlayerHit { origin: grenade.origin, impact: grenade.position(),
                            part: TargetPart::Body, amount: direct.damage, rewind: 0, melee: false, hard_headed: false });
                    }
                    continue;
                }
                // A shot mine's blast belongs to its shooter.
                let source = grenade.shot_by.and_then(|by| self.members.iter().position(|seat| seat.member.conn() == by)).unwrap_or(source);
                // A stuck grenade explodes on its victim, wherever they went.
                let origin = grenade.stuck.and_then(|stuck| stuck.victim)
                    .and_then(|(victim, _)| self.members.iter().find(|seat| seat.member.conn() == victim))
                    .and_then(|seat| seat.member.gameplay.as_ref().map(|gameplay| above(gameplay.player.position.position, BODY_HEIGHT)))
                    .unwrap_or(grenade.blast_origin());
                self.explode(source, weapon, origin, build.blasts[&weapon], None, Some(grenade), collision);
            }
        }
    }

    /// An armed mine goes off when a living hostile soldier is within its trigger radius and in its sight.
    pub(super) fn mine_triggers(&mut self) {
        let opened = self.opened_checkpoints();
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            let now = member.server_clock();
            let team = member.team;
            let Some(gameplay) = member.gameplay.as_ref() else { continue; };
            let mines = gameplay.player.abilities.armed_mines(now);
            if mines.is_empty() || team.is_none() { continue; }
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let triggered: Vec<Id> = mines.into_iter().filter(|&(_, position, radius)| {
                let origin = above(position, 0.1);
                self.members.iter().any(|seat| {
                    let Some(player) = seat.member.gameplay.as_ref().map(|gameplay| &gameplay.player) else { return false };
                    let body = above(player.position.position, BODY_HEIGHT);
                    seat.member.team.is_some_and(|other| Some(other) != team) && player.alive()
                        && distance(origin, body) <= radius && collision.is_none_or(|map| !map.blocked(origin, body, Query::Sight))
                })
            }).map(|(instance, _, _)| instance).collect();
            if triggered.is_empty() { continue; }
            let member = &mut self.members[owner].member;
            let build = member.build;
            let gameplay = member.gameplay.as_mut().expect("checked above");
            let mut frames = Vec::new();
            for instance in triggered { frames.extend(gameplay.player.abilities.trigger_mine(build, instance, &member.ids, now)); }
            self.members[owner].send(("mine-triggered", frames), &self.log);
            self.show(owner);
        }
    }

    /// A hostile bullet that passes a placed mine destroys it. Clients neither stop bullets at mines nor report
    /// them as hit entities, so the server tests each bullet's path, from its origin to its first contact,
    /// against the mine.
    pub(super) fn shoot_mines(&mut self, shooter: usize, shot: &super::super::gameplay::AcceptedShot) {
        /// How close a bullet path must pass the mine's centre, a little above where it landed.
        const MINE_HIT_RADIUS: f32 = 0.3;
        const MINE_CENTRE_HEIGHT: f32 = 0.05;
        let (shooter_conn, team) = (self.members[shooter].member.conn(), self.members[shooter].member.team);
        if team.is_none() { return; }
        let paths: Vec<([f32; 3], [f32; 3])> = shot.action.rays.iter().filter(|ray| ray.shot.is_some())
            .filter_map(|ray| Some((ray.origin?, ray.hits.first().map_or(ray.end, |hit| hit.impact)))).collect();
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            if member.team.is_none() || member.team == team { continue; }
            let Some(gameplay) = member.gameplay.as_ref() else { continue };
            let struck = |placed: Vec<(Id, [f32; 3])>| -> Vec<Id> { placed.into_iter()
                .filter(|&(_, at)| paths.iter().any(|&(from, to)| segment_distance(above(at, MINE_CENTRE_HEIGHT), from, to) <= MINE_HIT_RADIUS))
                .map(|(instance, _)| instance).collect() };
            let (mines, charges) = (struck(gameplay.player.abilities.placed_mines()), struck(gameplay.player.abilities.placed_c4()));
            if mines.is_empty() && charges.is_empty() { continue; }
            let member = &mut self.members[owner].member;
            let (build, now) = (member.build, member.server_clock());
            let gameplay = member.gameplay.as_mut().expect("checked above");
            let mut frames = Vec::new();
            for &instance in &mines {
                frames.extend(gameplay.player.abilities.shoot_mine(build, instance, shooter_conn, &member.ids, now));
            }
            for &instance in &charges {
                frames.extend(gameplay.player.abilities.shoot_c4(build, instance, shooter_conn, &member.ids, now));
            }
            self.log.event("mine-shot", json!({"instance": self.id, "owner": member.conn(), "shooter": shooter_conn,
                "mines": mines.len(), "c4": charges.len()}));
            self.members[owner].send(("mine-shot", frames), &self.log);
            self.show(owner);
        }
    }

    /// Starts the flashbang's look-at script on every soldier it may blind: everyone alive in range with a line of
    /// sight, teammates and the thrower included (hearing loss, shake). The victim's client reports its camera, and
    /// the server blinds the thrower and hostile victims from that (`Gameplay::on_flash_camera`): the `Blind` rule
    /// keeps its owner (`myOwner` default TRUE) and filters out friendlies.
    pub(super) fn flash_victims(&mut self) {
        let opened = self.opened_checkpoints();
        use super::super::skills::{Argument, StartRequest};
        let flashes: Vec<(usize, super::super::skills::Grenade)> = self.members.iter_mut().enumerate().flat_map(|(index, seat)| {
            let flashes = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.take_flashes());
            flashes.into_iter().map(move |grenade| (index, grenade))
        }).collect();
        for (source, grenade) in flashes {
            let crate::content::GrenadeEffect::Flash(flash) = grenade.effect else { continue };
            let member = &self.members[source].member;
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let position = grenade.position();
            let origin = above(position, 0.5);
            let (thrower, team) = (member.conn(), member.team);
            let mut reached = 0;
            for (victim, seat) in self.members.iter_mut().enumerate() {
                let member = &mut seat.member;
                let (build, now) = (member.build, member.server_clock());
                let blinds = victim == source || team.is_some() && member.team.is_some() && member.team != team;
                let source_agent = if victim == source { Some(LOCAL_PLAYER) } else {
                    member.remotes.get(&thrower).and_then(|remote| remote.as_ref()).map(|remote| remote.entity)
                };
                let Some(source_agent) = source_agent else { continue };
                let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| gameplay.player.alive()) else { continue };
                let eyes = above(gameplay.player.position.position, BODY_HEIGHT);
                if distance(origin, eyes) > flash.radius || collision.is_some_and(|map| map.blocked(origin, eyes, Query::Sight)) { continue; }
                if blinds && victim != source { reached += 1; }
                if let Some(brain) = &member.brain {
                    if blinds {
                        let heading = brain.heading();
                        let camera = above(gameplay.player.position.position, EYE_HEIGHT);
                        gameplay.blind_bot(build, &mut member.ids, flash, position, camera, [heading.sin(), 0., heading.cos()], now);
                    }
                    continue;
                }
                let instance = gameplay.player.inventory.instance();
                gameplay.flash_looks.push(super::super::talents::FlashLook { instance, flash, position, blinds, until: now + 5000 });
                let mut frames = super::super::events::announce(build, &mut member.ids, &[flash.look_at_script, instance]);
                frames.extend(StartRequest { actor: LOCAL_PLAYER, scripts: [flash.look_at_script, Id::NULL, Id::NULL], instance,
                    arguments: vec![
                        Argument { type_name: "float3".to_owned(), text: format!("{} {} {}", position[0], position[1], position[2]) },
                        Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", source_agent.to_guid()) },
                        Argument { type_name: "SkillScriptDeployInfoIdDataType".to_owned(),
                            text: format!("{{ ThrowId = {}, Type = \"Ballistic\", }}", grenade.throw_id()) },
                    ], flags: 0, reused_instance: false }.message(&member.ids, build));
                seat.send(("flash-look", frames), &self.log);
            }
            self.members[source].member.count_stat(super::super::progression::challenge_stat::DEVICE_STATUSES, reached);
        }
        let shield_flashes: Vec<(usize, super::super::skills::flash_shield::FlashPulse)> = self.members.iter_mut().enumerate().flat_map(|(index, seat)| {
            let flashes = seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.take_flash_shield_flashes());
            flashes.into_iter().map(move |pulse| (index, pulse))
        }).collect();
        for (source, pulse) in shield_flashes {
            let member = &self.members[source].member;
            let Some(gameplay) = member.gameplay.as_ref() else { continue };
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let pos = gameplay.player.position.position;
            let heading = gameplay.player.position.angle;
            let origin = above(pos, BODY_HEIGHT);
            let flash = pulse.as_content_flash();
            let (thrower, team) = (member.conn(), member.team);
            for (victim, seat) in self.members.iter_mut().enumerate() {
                if victim == source { continue; }
                let member = &mut seat.member;
                if team.is_none() || member.team.is_none() || member.team == team { continue; }
                let (build, now) = (member.build, member.server_clock());
                let Some(source_agent) = member.remotes.get(&thrower).and_then(|remote| remote.as_ref()).map(|remote| remote.entity) else { continue };
                let Some(gameplay) = member.gameplay.as_mut().filter(|gameplay| gameplay.player.alive()) else { continue };
                let victim_pos = gameplay.player.position.position;
                let eyes = above(victim_pos, BODY_HEIGHT);
                if !pulse.in_cone(pos, heading, victim_pos) || collision.is_some_and(|map| map.blocked(origin, eyes, Query::Sight)) { continue; }
                if let Some(brain) = &member.brain {
                    let vheading = brain.heading();
                    let camera = above(victim_pos, EYE_HEIGHT);
                    gameplay.blind_bot(build, &mut member.ids, flash, origin, camera, [vheading.sin(), 0., vheading.cos()], now);
                    continue;
                }
                let instance = gameplay.player.inventory.instance();
                gameplay.flash_looks.push(super::super::talents::FlashLook { instance, flash, position: origin, blinds: true, until: now + 5000 });
                let mut frames = super::super::events::announce(build, &mut member.ids, &[flash.look_at_script, instance]);
                frames.extend(StartRequest { actor: LOCAL_PLAYER, scripts: [flash.look_at_script, Id::NULL, Id::NULL], instance,
                    arguments: vec![
                        Argument { type_name: "float3".to_owned(), text: format!("{} {} {}", origin[0], origin[1], origin[2]) },
                        Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", source_agent.to_guid()) },
                        Argument { type_name: "SkillScriptDeployInfoIdDataType".to_owned(),
                            text: "{ ThrowId = 0, Type = \"Quick\", }".to_owned() },
                    ], flags: 0, reused_instance: false }.message(&member.ids, build));
                seat.send(("flash-look", frames), &self.log);
            }
        }
        for seat in &mut self.members {
            let member = &mut seat.member;
            let (build, now) = (member.build, member.server_clock());
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let frames = super::super::talents::Blind::tick(&mut gameplay.blind, build, &mut gameplay.player.inventory, &mut member.ids, now);
            if !frames.is_empty() { seat.send(("flash-blind", frames), &self.log); }
        }
    }

    /// Renews the smoke status on every living soldier inside a cloud, as its `AreaOfEffect` does each 0.1 s.
    pub(super) fn smoke_clouds(&mut self) {
        let clouds: Vec<([f32; 3], Id, crate::content::Smoke)> = self.members.iter_mut().flat_map(|seat| {
            let now = seat.member.server_clock();
            seat.member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.player.abilities.smoke_clouds(now))
        }).collect();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let (build, now) = (member.build, member.server_clock());
            let Some(gameplay) = member.gameplay.as_mut() else { continue };
            let feet = gameplay.player.position.position;
            let inside = gameplay.player.alive().then(|| clouds.iter().find(|(at, item, _)|
                build.smoke_clouds[item].contains(*at, feet, SOLDIER_HEIGHT)).map(|&(_, _, smoke)| smoke)).flatten();
            let frames = smoke_status(build, &mut member.ids, &mut gameplay.player.inventory, inside, &mut gameplay.smoked, now);
            if !frames.is_empty() { seat.send(("smoke-status", frames), &self.log); }
        }
    }

    /// Damages hostile soldiers and devices around `origin` unless a wall is between; `direct` was already hit.
    /// A grenade's own thrower is hurt too, except by a mine: its graph damages only the soldiers the server lists
    /// and spares crouched ones.
    pub(super) fn explode(&mut self, source: usize, weapon: Id, origin: [f32; 3], blast: crate::content::Blast,
        direct: Option<usize>, grenade: Option<super::super::skills::Grenade>, collision: Option<&Collision>) {
        let mine = grenade.and_then(|grenade| match grenade.effect { crate::content::GrenadeEffect::Mine(mine) => Some(mine), _ => None });
        // A shot mine's graph (`MineDestroyed`) deals its full damage, crouched or not.
        let spares_crouched = mine.filter(|_| grenade.is_some_and(|grenade| grenade.shot_by.is_none()));
        let hurts_source = grenade.is_some() && mine.is_none();
        let team = self.members[source].member.team;
        let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
            if index == source && !hurts_source || direct == Some(index) || team.is_none() || seat.member.team.is_none()
                || index != source && seat.member.team == team { return None; }
            let player = &seat.member.gameplay.as_ref()?.player;
            let impact = above(player.position.position, BODY_HEIGHT);
            let feet = player.position.position;
            let nearest = [feet[0], origin[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
            let damage = blast.damage((distance(origin, nearest) - SOLDIER_RADIUS).max(0.));
            let damage = match spares_crouched { Some(mine) if player.crouched && damage > 0. => mine.crouched_damage, _ => damage };
            // The mine's damage group gives nothing to a soldier whose raised shield faces it.
            let damage = if mine.is_some() && player.abilities.shield_part().is_some() && faces(player.position.angle, feet, origin) { 0. } else { damage };
            (player.alive() && damage > 0. && collision.is_none_or(|map| !map.blocked(origin, impact, Query::Shot) && !map.blocked(origin, impact, Query::Sight)))
                .then_some((index, impact, damage))
        }).collect();
        for (victim, impact, amount) in victims {
            self.damage_player(source, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body, amount, rewind: 0, melee: false, hard_headed: false });
        }
        for owner in 0..self.members.len() {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(deployment) = gameplay.player.abilities.deployment.filter(|d| d.linked() && d.alive() && !d.expired(now)
                && d.team(member.team).is_some_and(|t| Some(t) != team)) else { continue; };
            let at = deployment.position();
            let amount = blast.damage(distance(origin, at));
            if amount <= 0. || collision.is_some_and(|map| map.blocked(origin, at, Query::Shot)) { continue; }
            let before = deployment.remaining_health();
            let destroyed = gameplay.player.abilities.damage_deployment(amount, now);
            let frames = gameplay.player.abilities.deployment.expect("damaged device").health(member.build,
                gameplay.player.snapshot_clock(member.build, now), &member.ids);
            self.members[owner].send(("projectile-device-damage", frames), &self.log);
            self.count_device_damage(source, weapon, before.min(amount));
            if destroyed { self.credit_destroyed(source, owner, deployment); }
            self.show(owner);
        }
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            if !member.team.is_some_and(|t| Some(t) != team) { continue; }
            let Some(gameplay) = &member.gameplay else { continue; };
            let wires: Vec<_> = gameplay.player.abilities.active_shock_wires().iter()
                .map(|wire| (wire.object, wire.position, wire.hit_distance(origin)))
                .collect();
            for (object, pos, dist) in wires {
                let amount = blast.damage(dist);
                if amount <= 0. || collision.is_some_and(|map| map.blocked(origin, above(pos, 0.25), Query::Shot)) {
                    continue;
                }
                self.damage_shock_wire_by(source, owner, object, amount, weapon);
            }
        }
    }
}

/// Whether a soldier with `heading` at `feet` faces `point` (the mine graph's forward · direction >= 0).
fn faces(heading: f32, feet: [f32; 3], point: [f32; 3]) -> bool {
    heading.sin() * (point[0] - feet[0]) + heading.cos() * (point[2] - feet[2]) >= 0.
}

/// The distance from `point` to the segment `from`..`to`.
fn segment_distance(point: [f32; 3], from: [f32; 3], to: [f32; 3]) -> f32 {
    let along = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let length = along.iter().map(|v| v * v).sum::<f32>();
    let t = if length > 0. { ((0..3).map(|i| (point[i] - from[i]) * along[i]).sum::<f32>() / length).clamp(0., 1.) } else { 0. };
    distance(point, std::array::from_fn(|i| from[i] + t * along[i]))
}

/// Starts, renews or ends a soldier's smoke status.
fn smoke_status(build: &crate::build::Build, ids: &mut crate::wire::IdTable, inventory: &mut super::super::inventory::Inventory,
    inside: Option<crate::content::Smoke>, status: &mut Option<(Id, Id, u64)>, now: u64) -> Vec<u8> {
    use super::super::events::{self, TalentRuleState};
    match (inside, *status) {
        // Renew halfway, so the status never lapses between ticks.
        (Some(smoke), Some((instance, _, until))) if until <= now + smoke.status_ms / 2 => {
            *status = Some((instance, smoke.status_action, now + smoke.status_ms));
            events::talent_rule(build, LOCAL_PLAYER, instance, smoke.status_action, TalentRuleState::Refresh { remaining_ms: smoke.status_ms }, ids)
        }
        (Some(smoke), None) => {
            let instance = inventory.instance();
            *status = Some((instance, smoke.status_action, now + smoke.status_ms));
            let mut frames = events::announce(build, ids, &[smoke.status_action, instance]);
            frames.extend(events::talent_rule(build, LOCAL_PLAYER, instance, smoke.status_action, TalentRuleState::Activate { remaining_ms: smoke.status_ms }, ids));
            frames
        }
        // End it while it still runs: a lapsed status keeps hiding enemy outlines from its soldier (S2, live).
        (None, Some((instance, action, _))) => {
            *status = None;
            events::talent_rule(build, LOCAL_PLAYER, instance, action, TalentRuleState::End, ids)
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::segment_distance;

    #[test]
    fn a_bullet_path_passes_a_point_at_its_closest_approach() {
        assert_eq!(segment_distance([5., 0.2, 0.], [0., 0., 0.], [10., 0., 0.]), 0.2);
        // Beyond either end the nearest point is that end.
        assert_eq!(segment_distance([12., 0., 0.], [0., 0., 0.], [10., 0., 0.]), 2.);
        assert_eq!(segment_distance([1., 1., 1.], [1., 1., 1.], [1., 1., 1.]), 0.);
    }
}
