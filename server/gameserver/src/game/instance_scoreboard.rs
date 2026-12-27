//! The live scoreboard of a match for the panel.
use super::*;

impl Instances {
    /// The scoreboard of every running match, at most a second old.
    pub fn scoreboards(&self) -> Value {
        let running = self.running.lock().expect("instances");
        running.values().filter_map(|entry| entry.status.lock().expect("instance status").scoreboard.clone()).collect()
    }
}

impl Instance {
    pub(super) fn scoreboard(&self) -> Option<Value> {
        let flow = self.match_flow.as_ref()?;
        let plan = self.members.iter().find_map(|seat| seat.member.match_plan())?;
        let now = crate::game::time::now();
        let players: Vec<Value> = self.members.iter().map(|seat| {
            let (member, stats) = (&seat.member, &seat.member.stats);
            let refused = member.gameplay.as_ref().map_or(0, |gameplay| gameplay.rejected_shots + gameplay.implausible_moves
                + gameplay.rejected_hits.values().sum::<u64>());
            let flags = member.gameplay.as_ref().filter(|_| member.brain.is_none()).map_or_else(Vec::new, |gameplay| gameplay.conduct.flags());
            json!({"profile": member.admission.player.profile, "name": member.admission.player.name, "bot": member.brain.is_some(),
                "team": member.team, "kills": stats.kills, "playerKills": stats.player_kills, "deaths": stats.deaths, "assists": stats.assists,
                "headshotKills": stats.headshot_kills, "damage": stats.damage, "score": stats.score, "ping": member.reported_ping, "refused": refused, "flags": flags})
        }).collect();
        Some(json!({"match": plan.instance(), "build": self.members[0].member.build.app_build_id, "map": plan.map.key, "mode": plan.mode.key,
            "state": format!("{:?}", flow.current(now).state), "secondsLeft": flow.seconds_left(now), "scores": flow.scores(), "players": players}))
    }
}
