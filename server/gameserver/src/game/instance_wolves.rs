use super::*;

impl Instance {
    pub(super) fn legions(&mut self) {
        let opened = self.opened_checkpoints();
        for owner in 0..self.members.len() {
            let member = &self.members[owner].member;
            let now = member.server_clock();
            let Some(device) = member.gameplay.as_ref().and_then(|g| g.player.abilities.deployment) else { continue; };
            let Some(config) = device.legion(now) else { continue; };
            let (controller, side) = device.taken_by().unwrap_or((member.conn(), member.team));
            let Some(source) = self.members.iter().position(|seat| seat.member.conn() == controller) else { continue; };
            let collision = member.match_plan().and_then(|plan| collision::for_map(member.build, plan.map, opened));
            let collision = collision.as_ref();
            let navigation = member.match_plan().and_then(|plan| super::super::navigation::for_map(member.build, plan.map));
            // A prey that died, left or vanished into active camo frees the lock for another enemy.
            if let Some(prey_conn) = device.prey() {
                let prey_alive = self.members.iter().any(|seat| {
                    seat.member.conn() == prey_conn
                        && seat.member.gameplay.as_ref().is_some_and(|g| g.player.alive()
                            && g.player.ai_can_target(member.build, seat.member.server_clock()))
                });
                if !prey_alive {
                    let member = &mut self.members[owner].member;
                    let frames = member.gameplay.as_mut().map_or_else(Vec::new, |g| {
                        g.player.abilities.clear_legion_prey(member.build, &member.ids)
                    });
                    if !frames.is_empty() {
                        self.members[owner].send(("legion-clear-prey", frames), &self.log);
                        self.show(owner);
                    }
                }
            }
            let member = &self.members[owner].member;
            let Some(device) = member.gameplay.as_ref().and_then(|g| g.player.abilities.deployment) else { continue; };
            let target = self.members.iter().filter_map(|seat| {
                if side.is_none() || seat.member.team.is_none() || seat.member.team == side { return None; }
                let player = &seat.member.gameplay.as_ref()?.player;
                if !player.alive() || !player.ai_can_target(member.build, seat.member.server_clock()) { return None; }
                let point = above(player.position.position, config.flight_height);
                let range = distance(device.position(), point);
                let locked = device.prey() == Some(seat.member.conn());
                if device.prey().is_some() && !locked { return None; }
                (locked || range <= config.detect_radius && collision.is_some_and(|map| in_sight(map, device.position(), point)))
                    .then_some((seat.member.conn(), point, range))
            }).min_by(|a, b| a.2.total_cmp(&b.2));
            if device.legion_detonates(now, target.map(|(_, at, _)| at)) {
                let origin = device.position();
                let victims: Vec<_> = self.members.iter().enumerate().filter_map(|(victim, seat)| {
                    if side.is_none() || seat.member.team.is_none() || seat.member.team == side { return None; }
                    let player = &seat.member.gameplay.as_ref()?.player;
                    let impact = above(player.position.position, BODY_HEIGHT);
                    if !player.alive()
                        || collision.is_some_and(|map| map.blocked(origin, impact, Query::Shot))
                        || self.segment_defense_hit(side, None, origin, impact).is_some() { return None; }
                    let amount = config.blast.damage(distance(origin, impact));
                    (amount > 0.).then_some((victim, impact, amount))
                }).collect();
                let member = &mut self.members[owner].member;
                let gameplay = member.gameplay.as_mut().expect("Legion owner");
                let frames = gameplay.player.abilities.detonate_legion(member.build, &mut gameplay.player.inventory, &mut member.ids, now);
                self.members[owner].send(("legion-detonate", frames), &self.log);
                self.show(owner);
                for (victim, impact, amount) in victims {
                    self.damage_player(source, victim, device.weapon(), PlayerHit { origin, impact, part: TargetPart::Body,
                        amount, rewind: 0, melee: false, hard_headed: false });
                }
            } else if let Some((target, mut goal, _)) = target {
                // When the locked target ducks around a wall, route via the map's navmesh instead of flying into the wall.
                if collision.is_some_and(|map| !in_sight(map, device.position(), goal))
                    && let Some(nav) = navigation
                {
                    let floor_from = [device.position()[0], device.position()[1] - config.flight_height, device.position()[2]];
                    let floor_to = [goal[0], goal[1] - config.flight_height, goal[2]];
                    let path = nav.route(floor_from, floor_to);
                    if let Some(&waypoint) = path.first() {
                        goal = above(waypoint, config.flight_height);
                    }
                }
                let member = &mut self.members[owner].member;
                let frames = member.gameplay.as_mut().expect("Legion owner").player.abilities
                    .fly_legion(member.build, target, goal, now, collision, &member.ids);
                if !frames.is_empty() { self.members[owner].send(("legion-flight", frames), &self.log); }
                self.show(owner);
            }
        }
    }
}
