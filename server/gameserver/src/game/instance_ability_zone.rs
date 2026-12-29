//! The Practice Zone's closed "Abilities & Ultras" area, as `scr_trainingfield_TeamZone` ran it: bots appear while a player
//! is there, and a key switches what they do. The clients no longer load that script, so the world does
//! all of it. The script's spawn points are not in the clients' data either; where the aim targets do not give a place away,
//! the bots stand where their behaviour works.
use super::*;
use super::super::{bots::{Drill, ForceUse}, data_storage::{self, Item, Value}, events, match_info::{self, PracticeNotice, PracticePlace}, team::Team,
    practice_courses::{CHALLENGE_SWITCH, TARGET_RADIUS}, zone_control};
use crate::{content::{Spawn, in_prism}, wire::{IdTable, Writer}};

/// The hall's floor: the lowest and highest x and z.
const HALL: [[f32; 2]; 2] = [[-767., 224.], [-735., 274.]];
/// Feet heights that count as inside; the walkways of the neighbouring areas lie in this range too.
const HEIGHTS: [f32; 2] = [20., 45.];
/// The bots stay until every player is this far outside the hall. The Practice spawn is farther away.
const LEAVE_MARGIN: f32 = 10.;
const RESPAWN_MS: u64 = 3000;
const FLOOR: f32 = 25.5;
/// The script's volume, which owns what the HUD shows of the area.
const VOLUME: Id = Id { low: 0x93D8_B0CA_61D6_F64C, high: 0x000A_E237_924A_C2F6 };
/// The HUD's data of this area among the Practice Zone's stations.
const STATION: i32 = 1;
const ENTRY_SOUND: Id = Id { low: 0x478A_CDB0_A300_F653, high: 0x7FE9_57BF_9BAE_A3BD };
/// The volume whose visitors see the area's HUD and hear its voice (`Vol_TeamZone02`): origin, height and points.
const HUD_AREA: ([f32; 3], f32, [[f32; 2]; 8]) = ([-749.84, 24.08, 243.01], 11., [[-15.33, -20.29], [17.22, -21.05], [18.74, -0.16],
    [18.06, 8.68], [9.17, 15.31], [-11.35, 15.41], [-17.72, 9.34], [-19.61, -5.32]]);
/// The volume whose visitors get bots (`Vol_TeamZone01x`), which reaches into the entrance.
const BOT_AREA: ([f32; 3], f32, [[f32; 2]; 19]) = ([-749.65, 22., 238.9], 13., [[-23.33, -20.77], [-1.81, -22.07], [23.1, -23.12],
    [18.26, 6.26], [15.32, 18.12], [8.46, 18.38], [6.47, 27.96], [5.62, 32.74], [1.92, 32.14], [1.82, 33.94], [-2.13, 33.92],
    [-2.98, 32.62], [-5.25, 31.87], [-7.44, 26.69], [-7.65, 18.98], [-10.77, 19.47], [-14., 15.98], [-18.69, 9.3], [-23.33, -20.77]]);
/// The clients no longer load the area's own switch (2736B36561FBF9F4000B963528F592A4). The one of the Firing Range next door
/// reaches the area from there.
const SWITCH: Id = CHALLENGE_SWITCH;
/// The switch rests until nobody has touched it this long: one press switches once.
const SWITCH_REST: Duration = Duration::from_millis(500);
const REMINDER: Duration = Duration::from_secs(60);

/// What the area's bots do, in the order the key switches through.
/// The HUD names them by their number.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Behaviour {
    /// Three enemies stand and look at the middle.
    #[default]
    Static,
    /// Both teams shoot at each other.
    Shooting,
    /// Three enemies run in circles.
    Running,
    /// One enemy uses its ability and another its gadget, every few seconds.
    Skills,
}

impl Behaviour {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "static" => Self::Static,
            "shooting" => Self::Shooting,
            "running" => Self::Running,
            "skills" => Self::Skills,
            _ => return None,
        })
    }

    fn next(self) -> Self {
        match self {
            Self::Static => Self::Shooting,
            Self::Shooting => Self::Running,
            Self::Running => Self::Skills,
            Self::Skills => Self::Static,
        }
    }

    /// The bots: their team, place and drill.
    fn bots(self) -> Vec<(Team, Spawn, Drill)> {
        let at = |[x, z]: [f32; 2]| [x, FLOOR, z];
        let facing = |place: [f32; 2], look: [f32; 2]| Spawn { position: at(place), angle: (look[0] - place[0]).atan2(look[1] - place[1]) };
        match self {
            Self::Static => STATIC.map(|place| (Team::Bravo, facing(place, FRONT), Drill::Stand { look: at(FRONT) })).into(),
            Self::Shooting => SHOOTING.into_iter().flat_map(|[ally, enemy]| [
                (Team::Alpha, facing(ally, enemy), Drill::Spar), (Team::Bravo, facing(enemy, ally), Drill::Spar)]).collect(),
            Self::Running => RUNS.map(|[start, first, second]| (Team::Bravo, facing(start, first),
                Drill::Run { round: [first, second, start].map(at).into() })).into(),
            Self::Skills => CASTERS.into_iter().map(|(place, look, kind)| (Team::Bravo, facing(place, look), Drill::Cast { look: at(look), kind })).collect(),
        }
    }
}

/// Places as x and z.
const FRONT: [f32; 2] = [-750.6, 240.86];
const STATIC: [[f32; 2]; 3] = [[-754.6, 232.], [-750.6, 230.], [-746.6, 232.]];
/// The pairs of an ally and the enemy opposite.
const SHOOTING: [[[f32; 2]; 2]; 3] = [[[-742.1, 237.9], [-758.6, 237.9]], [[-744.1, 234.8], [-756.6, 234.8]], [[-746.6, 232.], [-754.2, 232.]]];
/// Each runner's start and the two points it passes before it is back.
const RUNS: [[[f32; 2]; 3]; 3] = [[[-750.6, 239.8], [-743., 237.7], [-757.6, 237.7]], [[-750.6, 230.3], [-760.5, 233.3], [-740.2, 233.]],
    [[-750.6, 225.3], [-742.8, 228.3], [-757.8, 228.3]]];
/// Who uses what towards which point: from either side into the open middle between the two curved walls, where the script
/// had abilities land. A gadget flies about ten metres.
const CASTERS: [([f32; 2], [f32; 2], ForceUse); 2] = [([-758.5, 234.], [-750.5, 232.8], ForceUse::Ability),
    ([-742.5, 233.6], [-752.5, 232.8], ForceUse::Gadget)];
/// The share of its damage a bot does to another one, so that they fight for a while.
const SPARRING_DAMAGE: f32 = 0.1;

/// The area's state in a Practice world.
#[derive(Debug, Default)]
pub(super) struct AbilityZone {
    behaviour: Behaviour,
    touched_at: Option<Instant>,
    /// Players inside: their connection, and when the voice next tells them about the switch.
    visitors: Vec<(usize, Option<Instant>)>,
}

fn in_hud_area(at: [f32; 3]) -> bool {
    let (origin, height, points) = HUD_AREA;
    in_prism(at, origin, height, &points)
}

fn in_bot_area(at: [f32; 3]) -> bool {
    let (origin, height, points) = BOT_AREA;
    in_prism(at, origin, height, &points)
}

/// Whether feet at this place are in the hall or within `margin` of it.
pub(super) fn near_hall([x, y, z]: [f32; 3], margin: f32) -> bool {
    let within = |at: f32, axis: usize| (HALL[0][axis] - margin..=HALL[1][axis] + margin).contains(&at);
    (HEIGHTS[0]..=HEIGHTS[1]).contains(&y) && within(x, 0) && within(z, 1)
}

/// Tells the HUD whether the player is inside and what the bots do, and lets the switch take their key.
fn show_area(build: &crate::build::Build, inside: bool, behaviour: Behaviour, ids: &IdTable) -> Vec<u8> {
    let fields = [("myIsPlayerInsideZone", Value::Bool(inside)), ("myButtonAction", Value::Text("UIScoreboardInGame")),
        ("myIsButtonVisible", Value::Bool(inside)), ("myBehaviorIndex", Value::Int(behaviour as i32))];
    let mut frames = data_storage::update(build, VOLUME, &[Item { kind: STATION, fields: &fields }], ids);
    let mut w = Writer::with_ids(ids);
    zone_control::write_components(&mut w, &[(SWITCH, 0, inside)]);
    frames.extend(w.into_message(build.events.object_state));
    frames
}

/// Whether a course target at `centre` reaches into a column that stands on `base`.
pub(super) fn in_column(base: [f32; 3], radius: f32, height: f32, centre: [f32; 3]) -> bool {
    (centre[0] - base[0]).hypot(centre[2] - base[2]) <= radius + TARGET_RADIUS
        && (base[1] - TARGET_RADIUS..=base[1] + height + TARGET_RADIUS).contains(&centre[1])
}

impl Instance {
    pub(super) fn is_practice(&self) -> bool {
        self.members.first().is_some_and(|seat| seat.member.world.kind == WorldKind::Practice)
    }

    /// Fells the Assault Course's targets that damage of the player at `source` reaches, by their centres. Practice has no
    /// baked collision, so walls stop none of it.
    pub(super) fn strike_course(&mut self, source: usize, struck: impl Fn([f32; 3]) -> bool) {
        let seat = &mut self.members[source];
        let member = &mut seat.member;
        let (build, now) = (member.build, member.server_clock());
        let Some(gameplay) = member.gameplay.as_mut() else { return; };
        let frames = gameplay.strike_course(build, &member.ids, now, struck);
        if !frames.is_empty() { seat.send(("course-targets", frames), &self.log); }
    }

    /// The same for an explosion.
    pub(super) fn blast_course(&mut self, source: usize, origin: [f32; 3], blast: crate::content::Blast) {
        self.strike_course(source, |centre| blast.damage((distance(origin, centre) - TARGET_RADIUS).max(0.)) > 0.);
    }

    /// The same for fire on the ground.
    pub(super) fn burn_course(&mut self, source: usize, patches: &[[f32; 3]], radius: f32) {
        self.strike_course(source, |centre| patches.iter().any(|patch|
            in_column(*patch, radius, SOLDIER_HEIGHT, centre)));
    }

    /// Keeps the area's bots while a player is there, and tells each player about it.
    pub(super) fn staff_ability_zone(&mut self) {
        if !self.is_practice() { return; }
        self.greet_ability_visitors();
        let staffed = self.members.iter().any(|seat| seat.member.brain.is_some());
        // Bots that are there stay until everyone is clear of the hall, so nobody at its edge makes them come and go.
        let near = |at| if staffed { near_hall(at, LEAVE_MARGIN) } else { in_bot_area(at) };
        match self.ability_visitors(near).first().map(|&index| self.members[index].member.build) {
            Some(build) if !staffed => {
                self.ability_zone.behaviour = Behaviour::default();
                self.add_ability_bots(build);
            }
            Some(_) => self.respawn_ability_bots(),
            None if staffed => self.remove_ability_bots(),
            None => {}
        }
    }

    /// The seats of the players who get the area's bots and are at a place that `there` accepts.
    fn ability_visitors(&self, there: impl Fn([f32; 3]) -> bool) -> Vec<usize> {
        self.members.iter().enumerate().filter(|(_, seat)| seat.member.playing() && seat.member.gameplay.as_ref()
            .is_some_and(|gameplay| gameplay.wants_ability_bots() && there(gameplay.player.position.position)))
            .map(|(index, _)| index).collect()
    }

    /// The HUD, sound and voice of a player who comes in, and later the voice's hint about the switch.
    fn greet_ability_visitors(&mut self) {
        let now = crate::game::time::now();
        let inside = self.ability_visitors(in_hud_area);
        let behaviour = self.ability_zone.behaviour;
        for (index, seat) in self.members.iter_mut().enumerate().filter(|(_, seat)| seat.member.brain.is_none()) {
            let member = &mut seat.member;
            let (build, conn) = (member.build, member.conn());
            let known = self.ability_zone.visitors.iter().position(|&(visitor, _)| visitor == conn);
            let mut frames = Vec::new();
            match (inside.contains(&index), known) {
                (true, None) => {
                    self.ability_zone.visitors.push((conn, Some(now + REMINDER)));
                    frames.extend(events::announce(build, &mut member.ids, &[VOLUME, ENTRY_SOUND, SWITCH]));
                    frames.extend(show_area(build, true, behaviour, &member.ids));
                    frames.extend(events::agent_audio(build, LOCAL_PLAYER, ENTRY_SOUND, &member.ids));
                    frames.extend(match_info::practice_notification(build, &member.ids, PracticeNotice::Started, PracticePlace::AbilityArea));
                }
                (true, Some(visitor)) => {
                    let remind_at = &mut self.ability_zone.visitors[visitor].1;
                    if remind_at.is_some_and(|at| now >= at) {
                        *remind_at = Some(now + REMINDER);
                        frames.extend(match_info::practice_notification(build, &member.ids, PracticeNotice::Reminder, PracticePlace::AbilityArea));
                    }
                }
                (false, Some(visitor)) => {
                    self.ability_zone.visitors.remove(visitor);
                    frames.extend(show_area(build, false, behaviour, &member.ids));
                }
                (false, None) => {}
            }
            if !frames.is_empty() { seat.send(("ability-zone", frames), &self.log); }
        }
        let members = &self.members;
        self.ability_zone.visitors.retain(|&(conn, _)| members.iter().any(|seat| seat.member.conn() == conn));
    }

    /// The damage of a hit in this world: the area's bots go easy on each other.
    pub(super) fn spared_damage(&self, shooter: usize, victim: usize, amount: f32) -> f32 {
        let sparring = self.is_practice() && [shooter, victim].iter().all(|&index| self.members[index].member.brain.is_some());
        if sparring { amount * SPARRING_DAMAGE } else { amount }
    }

    /// A client's use of a prop; the area's switch changes the behaviour.
    pub(super) fn ability_zone_interaction(&mut self, index: usize, body: &[u8]) {
        let Ok((prop, _)) = super::super::bomb::Bomb::read_interaction(body) else { return };
        self.log.event("practice-interaction", json!({"instance": self.id, "conn": self.members[index].member.conn(), "prop": prop.to_guid()}));
        let member = &mut self.members[index].member;
        let now = member.server_clock();
        let frames = member.gameplay.as_mut().map_or_else(Vec::new, |gameplay| gameplay.use_station(member.build, &mut member.ids, prop, now));
        if !frames.is_empty() { self.members[index].send(("practice-station", frames), &self.log); }
        if prop == SWITCH { self.touch_ability_switch(index); }
    }

    fn touch_ability_switch(&mut self, index: usize) {
        if !self.ability_visitors(in_hud_area).contains(&index) { return; }
        let now = crate::game::time::now();
        let rested = self.ability_zone.touched_at.replace(now).is_none_or(|at| now >= at + SWITCH_REST);
        let conn = self.members[index].member.conn();
        // Whoever knows the switch needs no hint.
        if let Some((_, remind_at)) = self.ability_zone.visitors.iter_mut().find(|(visitor, _)| *visitor == conn) { *remind_at = None; }
        if rested { self.switch_ability_bots(self.ability_zone.behaviour.next()); }
    }

    /// Replaces the bots, and with them everything they deployed, by those of `behaviour`; does nothing without bots.
    fn switch_ability_bots(&mut self, behaviour: Behaviour) {
        let Some(build) = self.members.iter().find(|seat| seat.member.brain.is_some()).map(|seat| seat.member.build) else { return };
        self.remove_ability_bots();
        self.ability_zone.behaviour = behaviour;
        self.add_ability_bots(build);
        let visitors = &self.ability_zone.visitors;
        for seat in self.members.iter_mut().filter(|seat| visitors.iter().any(|&(conn, _)| conn == seat.member.conn())) {
            let frames = show_area(seat.member.build, true, behaviour, &seat.member.ids);
            seat.send(("ability-zone", frames), &self.log);
        }
    }

    /// Switches to `behaviour`, or to the next one.
    pub(super) fn command_ability_zone(&mut self, behaviour: Option<Behaviour>) -> anyhow::Result<serde_json::Value> {
        anyhow::ensure!(self.is_practice() && self.members.iter().any(|seat| seat.member.brain.is_some()),
            "nobody is in the Practice Zone's Abilities & Ultras area");
        self.switch_ability_bots(behaviour.unwrap_or_else(|| self.ability_zone.behaviour.next()));
        Ok(json!({"instance": self.id, "behaviour": format!("{:?}", self.ability_zone.behaviour).to_lowercase()}))
    }

    fn add_ability_bots(&mut self, build: &'static crate::build::Build) {
        if !super::super::bots::supported(build) { return; }
        self.roam = Some(super::super::bots::LazyRoam::idle());
        let mut roster = super::super::bots::Roster::default();
        for (team, spawn, drill) in self.ability_zone.behaviour.bots() {
            match super::super::bots::practice_member(build, team, spawn, drill, &mut roster, self.log.clone()) {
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
        // Feet in the hallways to the Assault Course and the Firing Range.
        for hallway in [[-733., 25., 266.], [-767., 25., 266.], [-730., 25., 258.], [-770., 25., 258.]] { assert!(!in_hud_area(hallway) && !in_bot_area(hallway)); }
        assert!(in_hud_area([-750., 25.5, 250.]) && in_bot_area([-750., 25., 262.]) && !in_hud_area([-750., 25., 262.]));
        assert!(!near_hall(crate::content::get().practice_zone.spawn.position, LEAVE_MARGIN));
        let mut behaviour = Behaviour::default();
        for _ in 0..4 {
            assert!(behaviour.bots().iter().all(|(_, spawn, _)| near_hall(spawn.position, 0.)));
            behaviour = behaviour.next();
        }
        assert_eq!(behaviour, Behaviour::Static, "the switch goes round");
    }
}
