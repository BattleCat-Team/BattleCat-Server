//! What a match writes into its recording (`recording`), if the host keeps recordings.
use super::*;
use super::super::gameplay::AcceptedShot;
use super::super::match_info::GameModeState;
use super::super::recording::{self, Network, Pose, Ray, Recorder, Shot, centimetres};

const INTENT_INTERVAL: Duration = Duration::from_millis(250);
const OBJECTIVE_INTERVAL: Duration = Duration::from_millis(500);
const NETWORK_INTERVAL: Duration = Duration::from_secs(5);

/// Marks a hit on no known body part.
const NO_PART: u8 = 255;

/// A match's recording and what it last wrote of the things that rarely change.
#[derive(Default)]
pub(super) struct Taping {
    recorder: Option<Recorder>,
    finished: bool,
    flow: Value,
    objectives: Value,
    kits: HashMap<usize, Value>,
    flags: HashMap<usize, Value>,
    intents_at: Option<Instant>,
    objectives_at: Option<Instant>,
    network_at: Option<Instant>,
}

/// True once per `interval`.
fn due(last: &mut Option<Instant>, now: Instant, interval: Duration) -> bool {
    let due = last.is_none_or(|last| now.saturating_duration_since(last) >= interval);
    if due { *last = Some(now); }
    due
}

impl Instance {
    /// Records the tick that just ran: from the first round's start until the match is decided.
    pub(super) fn record_tick(&mut self, now: Instant) {
        if self.taping.finished { return; }
        let (Some(recordings), Some(flow)) = (&self.instances.recordings, &self.match_flow) else { return };
        let snapshot = flow.current(now);
        let state = snapshot.state as i32;
        if self.taping.recorder.is_none() {
            if !(GameModeState::RoundStart as i32..=GameModeState::RoundEnd as i32).contains(&state) { return; }
            let Some((build, plan)) = self.members.iter().find_map(|seat| Some((seat.member.build, seat.member.match_plan()?))) else { return };
            let about = json!({"match": plan.instance(), "map": plan.map.key, "mode": plan.mode.key, "build": build.name, "capacity": plan.capacity,
                "server": env!("CARGO_PKG_VERSION"), "simulated": self.instances.headless});
            let name = format!("{}_{}_{}", plan.map.key, plan.mode.key, self.id);
            self.taping.recorder = Some(Recorder::start(recordings.clone(), &name, about, now));
        }
        let mut taping = std::mem::take(&mut self.taping);
        let recorder = taping.recorder.as_mut().expect("a running recording");
        recorder.at(now);
        let flow = json!({"type": "flow", "state": format!("{:?}", snapshot.state), "round": flow.round(), "scores": flow.scores(), "attacker": flow.attacker()});
        if taping.flow != flow {
            recorder.event(&flow);
            taping.flow = flow;
        }
        if state > GameModeState::RoundEnd as i32 {
            recorder.event(&json!({"type": "end", "scoreboard": self.scoreboard()}));
            recorder.completed();
            self.taping = Taping { finished: true, ..Taping::default() };
            for seat in &mut self.members {
                if let Some(gameplay) = &mut seat.member.gameplay { gameplay.looks = None; }
            }
            return;
        }
        recorder.present(self.members.iter().map(|seat| seat.member.conn()));
        for seat in &mut self.members { record_soldier(&mut seat.member, &mut taping.kits, recorder); }
        if due(&mut taping.intents_at, now, INTENT_INTERVAL) {
            for member in self.members.iter().map(|seat| &seat.member) {
                if let Some(brain) = &member.brain { recorder.intent(member.conn(), brain.intent()); }
            }
        }
        if due(&mut taping.objectives_at, now, OBJECTIVE_INTERVAL) {
            let objectives = self.recorded_objectives();
            if taping.objectives != objectives {
                recorder.event(&json!({"type": "objectives", "at": objectives}));
                taping.objectives = objectives;
            }
        }
        if due(&mut taping.network_at, now, NETWORK_INTERVAL) {
            for member in self.members.iter_mut().map(|seat| &mut seat.member).filter(|member| member.brain.is_none()) {
                let conn = member.conn();
                let rtt = member.latency.rtt();
                let Some(gameplay) = member.gameplay.as_mut() else { continue };
                recorder.network(conn, &Network { rtt, jitter: gameplay.player.arrivals.jitter(),
                    shots_over_cadence: gameplay.rejected_shots, implausible_moves: gameplay.implausible_moves });
                let flags = json!(gameplay.conduct.flags());
                if taping.flags.get(&conn).unwrap_or(&json!([])) == &json!([]) && flags.as_array().is_some_and(|flags| !flags.is_empty()) {
                    gameplay.flagged_at = Some(recorder.seconds());
                }
                if taping.flags.get(&conn).unwrap_or(&json!([])) != &flags {
                    recorder.flags(conn, flags.clone());
                    taping.flags.insert(conn, flags);
                }
            }
        }
        self.taping = taping;
    }

    /// Spots of the mode's objectives with the team that holds each and the one that takes it.
    fn recorded_objectives(&self) -> Value {
        let mut spots: Vec<Value> = Vec::new();
        let mut add = |at: [f32; 3], held: Option<team::Team>, captor: Option<team::Team>, contested: bool| {
            spots.push(json!({"spot": centimetres(at).map(|axis| f64::from(axis) / 100.), "held": held, "captor": captor, "contested": contested}));
        };
        if let Some(escort) = &self.escort { add(escort.position(), None, None, false); }
        let areas = self.domination.as_ref().map(|mode| mode.objectives()).or_else(|| self.zone_control.as_ref().map(|mode| mode.objectives()))
            .or_else(|| self.occupy.as_ref().map(|mode| mode.objectives()));
        for area in areas.into_iter().flatten() { add(area.spot, area.held_by, area.captor, area.contested); }
        spots.into()
    }

    pub(super) fn record_shot(&mut self, index: usize, shot: &AcceptedShot) {
        let Some(recorder) = self.taping.recorder.as_mut() else { return };
        recorder.at(crate::game::time::now());
        let sender = &self.members[index].member;
        let victim = |entity: Id| sender.remotes.iter().find(|(_, remote)| remote.as_ref().is_some_and(|remote| remote.entity == entity)).map(|(&conn, _)| conn);
        let rays = shot.action.rays.iter().filter_map(|ray| Some(Ray { origin: ray.origin?, end: ray.end, hits: ray.hits.iter().map(|hit| {
            (victim(hit.entity), hit.part.and_then(super::super::damage_feedback::part_of).map_or(NO_PART, |part| part as u8))
        }).collect() })).collect();
        recorder.shot(sender.conn(), &Shot { weapon: shot.action.item_type, rounds: shot.rounds.max(0) as u32, rays });
    }

    pub(super) fn record_damage(&mut self, shooter: usize, victim: usize, damage: &recording::Damage) {
        let Some(recorder) = self.taping.recorder.as_mut() else { return };
        recorder.at(crate::game::time::now());
        recorder.damage(self.members[shooter].member.conn(), self.members[victim].member.conn(), damage);
    }

    pub(super) fn record_refused(&mut self, shooter: usize, weapon: Id, refused: &shots::Refused) {
        let Some(recorder) = self.taping.recorder.as_mut() else { return };
        recorder.at(crate::game::time::now());
        recorder.refused(self.members[shooter].member.conn(), self.members[refused.victim].member.conn(), weapon, refused.reason, refused.origin, refused.impact);
    }
}

fn record_soldier(member: &mut Member, kits: &mut HashMap<usize, Value>, recorder: &mut Recorder) {
    let conn = member.conn();
    if !recorder.knows(conn) {
        recorder.join(conn, json!({"name": member.admission.player.name, "profile": member.admission.player.profile, "team": member.team,
            "bot": member.brain.as_ref().map(|brain| format!("{:?}", brain.tier()).to_lowercase())}));
    }
    let bot = member.brain.is_some();
    let Some(gameplay) = member.gameplay.as_mut() else { return };
    // Bots look where their pose says at every tick; players turn between ticks.
    if !bot && let Some(looks) = gameplay.looks.replace(Vec::new()) { recorder.looks(conn, &looks); }
    let player = &gameplay.player;
    let (alive, held) = (player.alive(), player.inventory.held_weapon());
    let state = u8::from(alive) | u8::from(player.crouched) << 1 | u8::from(player.sprinting) << 2 | u8::from(player.sliding) << 3
        | u8::from(player.aiming) << 4;
    recorder.pose(conn, Pose { position: centimetres(player.position.position), yaw: recording::yaw_steps(player.position.angle), pitch: player.pitch,
        state, health: if alive { player.shown_health() } else { 0 }, weapon: held.map(|held| held.item_type), clip: held.map_or(0, |held| held.ammo.clip) });
    let Some((applied, loadout)) = player.applied.zip(player.loadout_contents.as_ref()) else { return };
    let kit = json!({"faction": applied.faction, "ability": applied.ability.to_guid(),
        "primary": loadout.primary.item_type.to_guid(), "secondary": loadout.secondary.item_type.to_guid()});
    if kits.get(&conn) != Some(&kit) {
        recorder.about(conn, "kit", kit.clone());
        kits.insert(conn, kit);
    }
}
