use super::*;
use super::super::skills::ballistic::{distance, soldier};

impl Instance {
    pub(super) fn turrets(&mut self) {
        for owner in 0..self.members.len() {
            let member = &mut self.members[owner].member;
            let now = member.server_clock();
            let owner_side = (member.conn(), member.team);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let Some(deployment) = gameplay.player.abilities.deployment.as_mut() else { continue; };
            let Some(turret) = deployment.standing_turret(now) else { continue; };
            let (conn, team) = deployment.taken_by().unwrap_or(owner_side);
            let origin = above(deployment.position(), 0.8);
            let weapon = deployment.weapon();
            let Some(source) = self.members.iter().position(|seat| seat.member.conn() == conn) else { continue; };
            let member = &self.members[owner].member;
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map));
            let target = self.members.iter().enumerate().filter_map(|(index, seat)| {
                if team.is_none() || seat.member.team.is_none() || team == seat.member.team { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                let impact = above(player.position.position, BODY_HEIGHT);
                let range = distance(origin, impact);
                (player.alive() && range <= turret.range && collision.is_some_and(|map| !map.blocked(origin, impact, Query::Sight)))
                    .then_some((index, impact, range))
            }).min_by(|a, b| a.2.total_cmp(&b.2));
            let tracked = target.map(|(index, point, _)| (self.members[index].member.conn(), point));
            let target_entity = target.and_then(|(index, _, _)| {
                let target = &self.members[index].member;
                let entity = self.members[owner].member.remotes.get(&target.conn())?.as_ref()?.entity;
                Some((entity, target.gameplay.as_ref()?.player.position.position))
            });
            let member = &mut self.members[owner].member;
            let abilities = &mut member.gameplay.as_mut().expect("turret owner").player.abilities;
            let entity = abilities.deployment.expect("standing turret").entity;
            let (aim, ray) = abilities.track_turret(turret, tracked, target_entity, now);
            let frames = super::super::npc::turret_aim(member.build, &member.ids, entity, LOCAL_PLAYER, aim);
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
                    self.damage_deployment(source, index, turret.damage_at(distance)),
                (_, Some((victim, impact, range, _))) => self.damage_player(source, victim, weapon, PlayerHit {
                    origin, impact, part: TargetPart::Body, amount: turret.damage_at(range), rewind: 0, melee: false }),
                _ => {}
            }
        }
    }

    pub(super) fn ballistic_weapons(&mut self) {
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let (now, team) = (member.server_clock(), member.team);
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let flights = std::mem::take(&mut gameplay.player.abilities.projectiles);
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map));
            let build = member.build;
            let mut active = Vec::new();
            for mut flight in flights {
                let blast = build.blasts.contains_key(&flight.weapon);
                let mut finished = false;
                while flight.stepped < now && !flight.expired(flight.stepped) && !finished {
                    let from = flight.position;
                    let to = flight.advance(now);
                    let wall = collision.and_then(|map| map.contact(from, to));
                    let end = wall.map_or(to, |(point, _)| point);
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
                            part: TargetPart::Body, amount: flight.damage(), rewind: 0, melee: false });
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
        if flight.config.round_scripts[1] != Id::NULL {
            let member = &mut self.members[source].member;
            let player = &mut member.gameplay.as_mut().expect("flight owner").player;
            let instance = player.inventory.instance();
            let frames = flight.impact_start(member.build, &mut member.ids, LOCAL_PLAYER, instance);
            self.members[source].send(("projectile-impact", frames), &self.log);
        }
        let team = self.members[source].member.team;
        let origin = flight.position;
        let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(index, seat)| {
            if index == source || direct == Some(index) || team.is_none() || seat.member.team.is_none() || seat.member.team == team { return None; }
            let player = &seat.member.gameplay.as_ref()?.player;
            let impact = above(player.position.position, BODY_HEIGHT);
            let feet = player.position.position;
            let nearest = [feet[0], origin[1].clamp(feet[1], feet[1] + SOLDIER_HEIGHT), feet[2]];
            let damage = blast.damage((distance(origin, nearest) - SOLDIER_RADIUS).max(0.));
            (player.alive() && damage > 0. && collision.is_none_or(|map| !map.blocked(origin, impact, Query::Shot)))
                .then_some((index, impact, damage))
        }).collect();
        for (victim, impact, amount) in victims {
            self.damage_player(source, victim, flight.weapon, PlayerHit { origin, impact, part: TargetPart::Body, amount, rewind: 0, melee: false });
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
            let destroyed = gameplay.player.abilities.damage_deployment(amount, now);
            let frames = gameplay.player.abilities.deployment.expect("damaged device").health(member.build,
                gameplay.player.snapshot_clock(member.build, now), &member.ids);
            self.members[owner].send(("projectile-device-damage", frames), &self.log);
            if destroyed {
                let member = &mut self.members[source].member;
                let player = &mut member.gameplay.as_mut().expect("shooter").player;
                let frames = player.abilities.add_charge(member.build, &player.inventory, super::super::abilities::ChargeEvent::SkillDestroyed, &member.ids);
                self.members[source].send(("projectile-device-charge", frames), &self.log);
            }
            self.show(owner);
        }
    }
}
