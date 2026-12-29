use super::*;
use super::super::events::{self, TalentRuleState};
use super::super::progression;
use super::super::remote_player::Shown;
use super::super::skills::UserStatus;

impl Instance {
    pub(super) fn combat_fields(&mut self) {
        let mut hits = Vec::new();
        let mut affected = Vec::new();
        for seat in &mut self.members {
            let member = &mut seat.member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let player = &mut gameplay.player;
            let mut frames = Vec::new();
            gameplay.combat_statuses.retain_mut(|status| {
                if !player.alive() || now >= status.until {
                    frames.extend(status.end(member.build, LOCAL_PLAYER, &member.ids));
                    player.abilities.show_status(Shown::StatusEnded { rule: status.rule });
                    false
                } else {
                    if status.graph.is_none() && status.kind.status_script.is_some() {
                        frames.extend(status.start_graph(member.build, LOCAL_PLAYER, player.inventory.instance(), &mut member.ids));
                        player.abilities.show_status(Shown::StatusGraph { rule: status.rule });
                    }
                    true
                }
            });
            if !frames.is_empty() { seat.send(("combat-field-status", frames), &self.log); }
        }
        for source in 0..self.members.len() {
            let member = &mut self.members[source].member;
            let now = member.server_clock();
            let Some(gameplay) = member.gameplay.as_mut() else { continue; };
            let areas = gameplay.player.abilities.take_area_damage(now);
            let team = member.team;
            for (_, weapon, area, origin) in areas {
                let origin = std::array::from_fn(|i| origin[i] + area.offset[i]);
                if area.damage > 0. {
                    self.strike_course(source, |centre| instance_ability_zone::in_column(origin, area.radius, area.height, centre));
                }
                for victim in 0..self.members.len() {
                    let member = &mut self.members[victim].member;
                    if team.is_none() || member.team.is_none() || member.team == team { continue; }
                    let now = member.server_clock();
                    let Some(gameplay) = member.gameplay.as_mut() else { continue; };
                    let player = &mut gameplay.player;
                    if !player.alive() || area.tech_targeted && !player.can_be_tech_targeted(member.build) { continue; }
                    let feet = player.position.position;
                    if (feet[0] - origin[0]).hypot(feet[2] - origin[2]) > area.radius
                        || feet[1] > origin[1] + area.height || feet[1] + SOLDIER_HEIGHT < origin[1] { continue; }
                    let mut frames = Vec::new();
                    if let Some(status) = gameplay.combat_statuses.iter_mut().find(|s| s.kind == area.status) {
                        status.until = now + area.status_ms;
                        frames.extend(events::talent_rule(member.build, LOCAL_PLAYER, status.rule, status.kind.status_action,
                            TalentRuleState::Refresh { remaining_ms: area.status_ms }, &member.ids));
                    } else {
                        let status = UserStatus { kind: area.status, rule: player.inventory.instance(), item: weapon, refill_ms: 0,
                            graph: None, remaining_ms: area.status_ms, until: now + area.status_ms };
                        frames.extend(status.activate(member.build, LOCAL_PLAYER, &mut member.ids));
                        player.abilities.show_status(Shown::Status(status));
                        gameplay.combat_statuses.push(status);
                        affected.push((source, weapon, victim));
                    }
                    self.members[victim].send(("combat-field-status", frames), &self.log);
                    if area.damage > 0. { hits.push((source, victim, weapon, origin, above(feet, BODY_HEIGHT), area.damage)); }
                }
            }
        }
        // One application per enemy: the area renews the status every tick while they stay inside.
        for (source, weapon, victim) in affected {
            if progression::is_skill(weapon, progression::skill_item::CHERRY_BOMB) {
                let victim = self.members[victim].member.conn();
                let member = &mut self.members[source].member;
                member.count_stat(progression::challenge_stat::CHERRY_BOMB_STATUSES, 1);
                member.badges.cherry_bombed(member.server_clock(), victim);
            }
        }
        for (source, victim, weapon, origin, impact, amount) in hits {
            self.damage_player(source, victim, weapon, PlayerHit { origin, impact, part: TargetPart::Body,
                amount, rewind: 0, melee: false, hard_headed: false });
        }
    }
}
