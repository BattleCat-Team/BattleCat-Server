//! The Practice Zone's closed "Abilities & Ultras" area: its bots, as `scr_trainingfield_TeamZone` spawned them.
//! The clients no longer load that script, so the world places its three allies and three enemies itself.
use super::*;
use crate::content::Spawn;

/// The hall's floor: the lowest and highest x and z.
const HALL: [[f32; 2]; 2] = [[-767., 224.], [-735., 274.]];
/// Feet heights that count as inside; the walkways of the neighbouring areas lie in this range too.
const HEIGHTS: [f32; 2] = [20., 45.];
/// The bots stay until every player is this far outside the hall. The Practice spawn is farther away.
const LEAVE_MARGIN: f32 = 10.;
const RESPAWN_MS: u64 = 3000;
/// Where the script's running behaviour keeps each bot, as x and z: around the middle, enemies right of the entrance.
const FLOOR: f32 = 25.5;
const ALLIES: [[f32; 2]; 3] = [[-743., 237.7], [-740.2, 233.], [-742.8, 228.3]];
const ENEMIES: [[f32; 2]; 3] = [[-757.6, 237.7], [-760.5, 233.3], [-757.8, 228.3]];

fn near_hall([x, y, z]: [f32; 3], margin: f32) -> bool {
    let within = |at: f32, axis: usize| (HALL[0][axis] - margin..=HALL[1][axis] + margin).contains(&at);
    (HEIGHTS[0]..=HEIGHTS[1]).contains(&y) && within(x, 0) && within(z, 1)
}

impl Instance {
    /// Keeps the area's bots while a player is there.
    pub(super) fn staff_ability_zone(&mut self) {
        let staffed = self.members.iter().any(|seat| seat.member.brain.is_some());
        let margin = if staffed { LEAVE_MARGIN } else { 0. };
        let visitor = self.members.iter().map(|seat| &seat.member).find(|member| member.playing() && member.gameplay.as_ref()
            .is_some_and(|gameplay| gameplay.wants_ability_bots() && near_hall(gameplay.player.position.position, margin)));
        let practice = self.members.first().is_some_and(|seat| seat.member.world.kind == WorldKind::Practice);
        if !practice { return; }
        match visitor.map(|member| member.build) {
            Some(build) if !staffed => self.add_ability_bots(build),
            Some(_) => self.respawn_ability_bots(),
            None if staffed => self.remove_ability_bots(),
            None => {}
        }
    }

    fn add_ability_bots(&mut self, build: &'static crate::build::Build) {
        if !super::super::bots::supported(build) { return; }
        self.roam = Some(super::super::bots::LazyRoam::idle());
        let mut roster = super::super::bots::Roster::default();
        for (team, places) in [(team::Team::Alpha, ALLIES), (team::Team::Bravo, ENEMIES)] {
            for [x, z] in places {
                // They face the entrance.
                let spawn = Spawn { position: [x, FLOOR, z], angle: 0. };
                match super::super::bots::practice_member(build, team, spawn, &mut roster, self.log.clone()) {
                    Ok(member) => {
                        self.log.event("ability-bot-joined", json!({"instance": self.id, "conn": member.conn(), "team": team, "position": spawn.position}));
                        // Bots send nothing; their seat's queue stays unused.
                        let (outgoing, _) = channel(1);
                        self.members.push(Seat { member, outgoing, slot: self.next_slot });
                        self.next_slot += 1;
                    }
                    Err(error) => self.log.event("bot-failed", json!({"instance": self.id, "error": format!("{error:#}")})),
                }
            }
        }
        self.sync_teams();
    }

    fn remove_ability_bots(&mut self) {
        let bots: Vec<usize> = self.members.iter().filter(|seat| seat.member.brain.is_some()).map(|seat| seat.member.conn()).collect();
        self.members.retain(|seat| seat.member.brain.is_none());
        for conn in bots { self.forget(conn, None); }
        self.log.event("ability-bots-left", json!({"instance": self.id}));
    }

    fn respawn_ability_bots(&mut self) {
        for seat in self.members.iter_mut().filter(|seat| seat.member.brain.is_some()) {
            let member = &mut seat.member;
            let now = member.server_clock();
            let gameplay = member.gameplay.as_mut().expect("a bot plays");
            if !gameplay.dead() {
                gameplay.died_at = None;
                continue;
            }
            if now < *gameplay.died_at.get_or_insert(now) + RESPAWN_MS { continue; }
            // A bot has no client: nothing to send.
            if let Err(error) = gameplay.respawn_chosen(member.build, &mut member.ids, now) {
                self.log.event("ability-bot-respawn-failed", json!({"conn": member.conn(), "error": format!("{error:#}")}));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hall_is_apart_from_the_practice_spawn() {
        assert!(!near_hall(crate::content::get().practice_zone.spawn.position, LEAVE_MARGIN));
        assert!(ALLIES.iter().chain(&ENEMIES).all(|&[x, z]| near_hall([x, FLOOR, z], 0.)));
    }
}
