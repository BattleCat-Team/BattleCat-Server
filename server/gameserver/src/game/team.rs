//! Competitive team membership, independent of the player's character faction.

use serde::Serialize;

use crate::{build::Build, wire::{Id, IdTable, Writer}};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[repr(u8)]
pub enum Team { Alpha, Bravo }

impl Team {
    pub fn opponent(self) -> Team {
        match self { Team::Alpha => Team::Bravo, Team::Bravo => Team::Alpha }
    }
}

/// Fill the smaller team on entry; a tie starts with Alpha. Existing players keep their team.
pub fn for_join(teams: impl Iterator<Item = Option<Team>>) -> Team {
    let mut counts = [0usize; 2];
    for team in teams.flatten() { counts[team as usize] += 1; }
    if counts[0] <= counts[1] { Team::Alpha } else { Team::Bravo }
}

/// Both PC builds reserve 12 for None, after the twelve native team slots.
pub fn native(team: Option<Team>) -> i32 {
    team.map_or(12, |team| team as i32)
}

pub fn message(build: &Build, entity: Id, team: Option<Team>, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.int(native(team));
    w.into_message(build.events.set_team)
}

/// The local player's teammate agents, using this recipient's entity IDs.
pub fn teammates(build: &Build, agents: &[Id], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.uint(agents.len() as u32);
    for &agent in agents { w.id(agent); }
    w.into_message(build.events.teammates)
}

/// What a visibility sensor holds about a target. `BCVisibilitySensor:GetVisibleAgents` selects targets that have
/// every bit of a mask (`2212e80`); `e8ecf0` keeps the `VISIBLE` ones in the sensor's visible set.
pub const VISIBLE: u8 = 2;
/// A firing teammate, whose minimap icon animates: audible (4) and friendly (16).
pub const AUDIBLE_TEAMMATE: u8 = 4 | 16;

/// What `owner`'s visibility sensor sees (S3 7, handler `17f1040` → `e8ecf0`): target agent and flags. Overhead
/// labels list only visible agents. Targets not named keep their state.
pub fn sensor(build: &Build, owner: Id, targets: &[(Id, u8)], ids: &IdTable) -> Vec<u8> {
    let Some(delimiter) = build.events.agent_visibility else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(owner);
    w.uint(targets.len() as u32);
    for &(agent, flags) in targets {
        w.id(agent);
        w.byte(flags);
    }
    w.into_message(delimiter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    #[test]
    fn sensor_targets_match_the_original_reader() {
        let (teammate, enemy) = (Id { low: 0x30001, ..LOCAL_PLAYER }, Id { low: 0x30002, ..LOCAL_PLAYER });
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, teammate, enemy]);
        let event = Message::parse(&sensor(season3(), LOCAL_PLAYER, &[(teammate, VISIBLE), (enemy, 0)], &ids)).unwrap();
        assert_eq!(event.opcode, 7);
        // The native reader 21775b0 consumes it completely: owner, then entries (vtable 4cbd898) with flags 2 and 0.
        assert_eq!(event.body, fixture!("season3-sensor-targets"));
        let season2 = Message::parse(&sensor(season2(), LOCAL_PLAYER, &[(teammate, VISIBLE), (enemy, 0)], &ids)).unwrap();
        assert_eq!((season2.opcode, season2.body), (5, event.body), "S2 5 shares S3 7's layout (`1a55320`)");
    }

    #[test]
    fn assignments_match_both_native_encoders_decoders_and_validators() {
        let entity = Id { low: 0x30001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        for build in [season2(), season3()] {
            for (team, expected) in [(Some(Team::Alpha), fixture!("set-team-alpha-raw")),
                (Some(Team::Bravo), fixture!("set-team-bravo-raw")), (None, fixture!("set-team-none-raw"))] {
                let event = Message::parse(&message(build, entity, team, &ids)).unwrap();
                assert_eq!(event.opcode, build.events.set_team);
                assert_eq!(event.body, expected);
            }
        }
    }

    #[test]
    fn teammate_lists_match_both_native_codecs_and_validators() {
        let agents = [Id { low: 0x30001, ..LOCAL_PLAYER }, Id { low: 0x30002, ..LOCAL_PLAYER }];
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER]); ids.add(&agents);
        for build in [season2(), season3()] {
            for (agents, expected) in [(&agents[..], fixture!("teammates-two-raw")), (&[][..], fixture!("teammates-empty-raw"))] {
                let event = Message::parse(&teammates(build, agents, &ids)).unwrap();
                assert_eq!(event.opcode, build.events.teammates);
                assert_eq!(event.body, expected);
            }
        }
    }
}
