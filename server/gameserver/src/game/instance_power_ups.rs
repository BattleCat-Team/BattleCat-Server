//! Lum Hunt's power-ups in a running match: who collects them and what they give.
use super::*;
use super::super::power_ups::PowerUps;
use super::super::remote_player::Shown;
use super::super::skills::UserStatus;
use crate::build::{PowerUpKind, PowerUpRules};

impl Instance {
    /// Ends the power-ups that ran out or whose soldier died, and hands out those collected this tick.
    pub(super) fn play_power_ups(&mut self, now: Instant, soldiers: &[(usize, team::Team, [f32; 3])]) {
        let Some(power_ups) = self.hot_shot.as_mut().and_then(|hot_shot| hot_shot.power_ups.as_mut()) else { return };
        let (rules, update) = (power_ups.rules(), power_ups.tick(now, soldiers));
        for index in 0..self.members.len() { self.age_power_ups(index, rules); }
        if !update.appeared.is_empty() || !update.collected.is_empty() {
            let power_ups = self.hot_shot.as_ref().and_then(|hot_shot| hot_shot.power_ups.as_ref()).expect("power-ups");
            for seat in &mut self.members {
                let member = &mut seat.member;
                if !member.ready || member.brain.is_some() { continue; }
                let mut frames = PowerUps::hide(member.build, update.collected.iter().map(|&(power_up, _)| power_up), &member.ids);
                frames.extend(power_ups.show(member.build, &update.appeared, &mut member.ids));
                seat.send(("power-ups", frames), &self.log);
            }
        }
        for (power_up, conn) in update.collected {
            self.log.event("power-up-collected", json!({"instance": self.id, "conn": conn, "kind": format!("{:?}", power_up.kind)}));
            if let Some(index) = self.members.iter().position(|seat| seat.member.conn() == conn) { self.give_power_up(index, power_up.kind, rules); }
        }
    }

    fn give_power_up(&mut self, index: usize, kind: PowerUpKind, rules: &PowerUpRules) {
        self.end_power_ups(index, rules, |running, _| running == kind);
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        let (now, build) = (member.server_clock(), member.build);
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let player = &mut gameplay.player;
        let status = UserStatus { kind: rules.status(kind), rule: player.inventory.instance(), item: Id::NULL, refill_ms: 0, graph: None,
            remaining_ms: rules.duration_ms, until: now + rules.duration_ms };
        gameplay.power_ups.push((kind, status));
        member.shown.push(Shown::Status(status));
        let mut frames = status.activate(build, LOCAL_PLAYER, &mut member.ids);
        match kind {
            PowerUpKind::Health => {
                frames.extend(super::super::events::announce(build, &mut member.ids, &[rules.extra_health.attribute]));
                frames.extend(player.set_power_up_health(build, rules.extra_health, rules.extra_health.amount, &member.ids, now));
            }
            PowerUpKind::Weapon => player.power_up_weapon = rules.weapon_bonus(),
        }
        seat.send(("power-up", frames), &self.log);
        self.show(index);
    }

    /// Starts the graph of a new status once the client has processed its rule, a tick after it, and ends old ones.
    fn age_power_ups(&mut self, index: usize, rules: &PowerUpRules) {
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        let (now, build) = (member.server_clock(), member.build);
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let alive = gameplay.player.alive();
        let mut frames = Vec::new();
        for (_, status) in &mut gameplay.power_ups {
            if status.graph.is_none() { frames.extend(status.start_graph(build, LOCAL_PLAYER, gameplay.player.inventory.instance(), &mut member.ids)); }
        }
        if !frames.is_empty() { seat.send(("power-up-graph", frames), &self.log); }
        self.end_power_ups(index, rules, |_, status| !alive || now >= status.until);
    }

    fn end_power_ups(&mut self, index: usize, rules: &PowerUpRules, over: impl Fn(PowerUpKind, &UserStatus) -> bool) {
        let seat = &mut self.members[index];
        let member = &mut seat.member;
        let (now, build) = (member.server_clock(), member.build);
        let Some(gameplay) = member.gameplay.as_mut() else { return };
        let ended: Vec<_> = gameplay.power_ups.extract_if(.., |(kind, status)| over(*kind, status)).collect();
        if ended.is_empty() { return; }
        let mut frames = Vec::new();
        for (kind, status) in ended {
            frames.extend(status.end(build, LOCAL_PLAYER, &member.ids));
            member.shown.push(Shown::StatusEnded { rule: status.rule });
            match kind {
                PowerUpKind::Health => frames.extend(gameplay.player.set_power_up_health(build, rules.extra_health, 0, &member.ids, now)),
                PowerUpKind::Weapon => gameplay.player.power_up_weapon = Default::default(),
            }
        }
        seat.send(("power-up-ended", frames), &self.log);
        self.show(index);
    }
}
