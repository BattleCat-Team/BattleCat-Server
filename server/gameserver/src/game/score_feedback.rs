//! Native score records (kills, assists, healing, blocking) for the existing score-event HUD.

use crate::{build::{Build, Codec}, content::DestroyedScore, wire::{Id, IdTable, Writer}};

/// `ScoreData.myLifeTimeEvent` of Kill: kills within this time merge into one popup.
pub const LIFETIME_MS: u64 = 4_000;
/// The client decodes at most this many records per list.
pub const MAX_RECORDS: usize = 0x2000;

/// `ScoreBonusData` "Kill Streak" (`BCShared_ScoreEventTypeBonus` 9, `score_bonus.juice`): 50 for every kill after
/// the first in one life.
pub const KILL_STREAK: i32 = 9;
const STREAK_SCORE: i32 = 50;
/// `ScoreBonusData` "Kill Assist" ("Assist Counts as Kill", bonus 5): no score of its own.
const KILL_ASSIST: i32 = 5;
/// The Savior bonuses (`score_bonus.juice`): "Savior" (1) for killing, "Savior Healing" (17) for healing and
/// "Savior Blocking" (20) for blocking while a teammate is under an enemy's fire.
const SAVIOR: i32 = 1;
const SAVIOR_HEALING: i32 = 17;
const SAVIOR_BLOCKING: i32 = 20;
/// Domination's kill bonuses (`score_bonus.juice` "Offensive" 3 and "Defensive" 4, 50 each).
const OFFENSIVE: i32 = 3;
const DEFENSIVE: i32 = 4;
const OBJECTIVE_BONUS_SCORE: i32 = 50;
/// Hot Shot's kill bonus (`score_bonus.juice` "High Value Target", bonus 8, 100).
const HIGH_VALUE_TARGET: i32 = 8;
const HIGH_VALUE_TARGET_SCORE: i32 = 100;
/// Bomb!'s bonus for killing the detonator's carrier (`score_bonus.juice` "ObjectiveCarrier_GM017", bonus 14, 400).
const BOMB_CARRIER: i32 = 14;
const BOMB_CARRIER_SCORE: i32 = 400;

/// A kill's objective bonus. The game data names the bonuses but not their rules (server policy): a kill in a point
/// the killer's team owns defends it, a kill in any other point attacks it. Killing the Hot Shot has its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectiveBonus {
    Offensive,
    Defensive,
    HotShot,
    BombCarrier,
}

/// The score event type a popup lists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Kill,
    DamageAssist,
    Heal,
    Blocking,
    GrenadeDefuse,
    Destroyed(crate::content::DestroyedScore),
    UltimateCancelled,
    /// Domination's capture events (`myMergeType` Capture), and Contesting.
    Capturing,
    Captured,
    CaptureAssist,
    Clearing,
    Cleared,
    ClearAssist,
    ReCapturing,
    Contesting,
    /// Escort's events: one each second at the payload, a checkpoint's reward and assist, and the roll-back.
    EscortingPayload,
    DefendingPayload,
    PayloadReachedCheckpoint,
    PayloadCheckpointAssist,
    PayloadRetreatInitiated,
    PayloadRetreatStopped,
    /// Hot Shot's events: an enemy bounty, the killer's assist when a teammate collects it, an allied bounty denied,
    /// and each interval as the Hot Shot.
    BountyPickUp,
    PickUpAssist,
    BountyDenied,
    HotShot,
    /// Bomb!'s events: a terminal defused, and one planted.
    BombDefused,
    BombPlanted,
}

impl Kind {
    /// `BCShared_ScoreEventType`.
    fn native(self) -> i32 {
        match self {
            Kind::Kill => 1,
            Kind::DamageAssist => 2,
            Kind::Heal => 26,
            Kind::Blocking => 28,
            Kind::GrenadeDefuse => 17,
            Kind::Destroyed(DestroyedScore::TurretDestroyed) => 18,
            Kind::Destroyed(DestroyedScore::ShieldDestroyed) => 19,
            Kind::Destroyed(DestroyedScore::DroneDestroyed) => 20,
            Kind::Destroyed(DestroyedScore::SkillDestroyed) => 21,
            Kind::UltimateCancelled => 23,
            Kind::Capturing => 29,
            Kind::Captured => 30,
            Kind::CaptureAssist => 31,
            Kind::Clearing => 32,
            Kind::Cleared => 33,
            Kind::ClearAssist => 34,
            Kind::ReCapturing => 35,
            Kind::Contesting => 36,
            Kind::EscortingPayload => 38,
            Kind::DefendingPayload => 39,
            Kind::PayloadReachedCheckpoint => 40,
            Kind::PayloadCheckpointAssist => 41,
            Kind::PayloadRetreatInitiated => 42,
            Kind::PayloadRetreatStopped => 43,
            Kind::BountyPickUp => 44,
            Kind::PickUpAssist => 45,
            Kind::BountyDenied => 46,
            Kind::HotShot => 47,
            Kind::BombDefused => 69,
            Kind::BombPlanted => 70,
        }
    }

    /// `ScoreData.myScore` (`score_data.juice`).
    pub fn score(self, build: &Build) -> i32 {
        match self {
            Kind::Kill => 100,
            Kind::DamageAssist => 50,
            Kind::Heal => build.heal_score,
            Kind::Blocking => 10,
            Kind::GrenadeDefuse => 50,
            Kind::Destroyed(_) => 50,
            Kind::UltimateCancelled => 100,
            Kind::Capturing | Kind::Clearing | Kind::ReCapturing => 25,
            Kind::Captured | Kind::Cleared => 100,
            Kind::CaptureAssist | Kind::ClearAssist | Kind::Contesting => 50,
            Kind::EscortingPayload | Kind::DefendingPayload => 50,
            Kind::PayloadReachedCheckpoint => 500,
            Kind::PayloadCheckpointAssist => 100,
            Kind::PayloadRetreatInitiated | Kind::PayloadRetreatStopped => 200,
            Kind::BountyPickUp | Kind::BountyDenied => 50,
            Kind::PickUpAssist => 25,
            Kind::HotShot => 10,
            Kind::BombDefused | Kind::BombPlanted => 2000,
        }
    }

    /// `ScoreData.myInterval`: the health healed or damage blocked that one event takes.
    fn interval(self) -> f32 {
        match self {
            Kind::Kill | Kind::DamageAssist | Kind::GrenadeDefuse | Kind::Destroyed(_) | Kind::UltimateCancelled | Kind::Capturing | Kind::Captured
                | Kind::CaptureAssist | Kind::Clearing | Kind::Cleared | Kind::ClearAssist | Kind::ReCapturing | Kind::Contesting
                | Kind::EscortingPayload | Kind::DefendingPayload | Kind::PayloadReachedCheckpoint | Kind::PayloadCheckpointAssist
                | Kind::PayloadRetreatInitiated | Kind::PayloadRetreatStopped | Kind::BountyPickUp | Kind::PickUpAssist
                | Kind::BountyDenied | Kind::HotShot | Kind::BombDefused | Kind::BombPlanted => 1.,
            Kind::Heal => 50.,
            Kind::Blocking => 50.,
        }
    }

    /// This type's Savior bonus and its score.
    pub fn savior(self) -> (i32, i32) {
        match self {
            Kind::Kill | Kind::DamageAssist | Kind::GrenadeDefuse | Kind::Destroyed(_) | Kind::UltimateCancelled | Kind::Capturing | Kind::Captured
                | Kind::CaptureAssist | Kind::Clearing | Kind::Cleared | Kind::ClearAssist | Kind::ReCapturing | Kind::Contesting
                | Kind::EscortingPayload | Kind::DefendingPayload | Kind::PayloadReachedCheckpoint | Kind::PayloadCheckpointAssist
                | Kind::PayloadRetreatInitiated | Kind::PayloadRetreatStopped | Kind::BountyPickUp | Kind::PickUpAssist
                | Kind::BountyDenied | Kind::HotShot | Kind::BombDefused | Kind::BombPlanted => (SAVIOR, 50),
            Kind::Heal => (SAVIOR_HEALING, 15),
            Kind::Blocking => (SAVIOR_BLOCKING, 15),
        }
    }
}

/// `BCShared_ScoreEventTypeBonus` of an objective bonus and its score.
fn objective_bonus(bonus: ObjectiveBonus) -> (i32, i32) {
    match bonus {
        ObjectiveBonus::Offensive => (OFFENSIVE, OBJECTIVE_BONUS_SCORE),
        ObjectiveBonus::Defensive => (DEFENSIVE, OBJECTIVE_BONUS_SCORE),
        ObjectiveBonus::HotShot => (HIGH_VALUE_TARGET, HIGH_VALUE_TARGET_SCORE),
        ObjectiveBonus::BombCarrier => (BOMB_CARRIER, BOMB_CARRIER_SCORE),
    }
}

/// A kill's objective bonus score.
pub fn objective_score(bonus: Option<ObjectiveBonus>) -> i32 {
    bonus.map_or(0, |bonus| objective_bonus(bonus).1)
}

/// `PvPStatistic "Default - Kills without Dying"` (`pvp_statistics.juice`).
/// `bc_pvp_hud_kill_counter` reads this stat via `OrganizedPvP:GetPvPStats` to show the top-right
/// killstreak counter (when >= 1) and trigger `Play_PF_KillStreak_5_10_etc` (at 10 and 20).
pub const KILLS_WITHOUT_DYING: Id = Id { low: 0x9F7DE20C6509D38D, high: 0x00033101F5E75292 };

/// Encodes a GameplayStatistics live update (S3 event 24, S2 event 21) for one integer stat.
pub fn pvp_stat_update(build: &Build, ids: &mut IdTable, stat: Id, value: u32) -> Vec<u8> {
    let Some(opcode) = build.events.gameplay_statistics_update else { return Vec::new(); };
    let mut frames = super::events::announce(build, ids, &[stat]);
    let mut w = Writer::with_ids(ids);
    w.uint(1);
    w.id(stat);
    w.uint(value);
    w.uint(0);
    w.uint(0);
    frames.extend(w.into_message(opcode));
    frames
}

/// The Kill Streak bonus of a life's `streak`th kill.
pub fn streak_bonus(streak: i32) -> i32 {
    STREAK_SCORE * (streak - 1).max(0)
}

/// One score event in the popup. `source` is a `BCShared_EventSourceType` value that selects its icon (0 = None,
/// the plain icon); `streak` counts the kills of the scorer's life, 0 outside player kills. A kill assist is a Kill
/// record of a player who did most of the damage but not the kill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Record {
    pub target: Id,
    pub source: i32,
    pub clock: i64,
    pub streak: i32,
    pub kill_assist: bool,
    pub savior: bool,
    pub objective: Option<ObjectiveBonus>,
}

impl Record {
    /// `BCShared_ScoreEventTypeBonus` and score pairs.
    fn bonuses(&self, kind: Kind) -> Vec<(i32, i32)> {
        let streak = streak_bonus(self.streak);
        (streak > 0).then_some((KILL_STREAK, streak)).into_iter()
            .chain(self.savior.then_some(kind.savior()))
            .chain(self.objective.map(objective_bonus))
            .chain(self.kill_assist.then_some((KILL_ASSIST, 0))).collect()
    }

    /// The record's score, its bonuses included.
    fn score(&self, build: &Build, kind: Kind) -> i32 {
        kind.score(build) + self.bonuses(kind).iter().map(|&(_, score)| score).sum::<i32>()
    }
}

/// The local player's popup of one score event type: records within the lifetime stack in order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Popup {
    kind: Kind,
    records: Vec<Record>,
    total: i32,
    bonus_totals: Vec<(i32, i32)>,
    expires_at: Option<u64>,
    /// Healing or blocking toward the next event, per player (connection) it was for.
    progress: Vec<(usize, f32)>,
}

impl Popup {
    pub fn new(kind: Kind) -> Self {
        Self { kind, ..Self::default() }
    }

    pub fn kind(&self) -> Kind { self.kind }

    /// Shows `record` with the records still on screen; each record restarts the lifetime.
    pub fn add(&mut self, build: &Build, record: Record, now: u64, ids: &IdTable) -> Vec<u8> {
        self.total = self.total.saturating_add(1);
        for (bonus, score) in record.bonuses(self.kind) {
            match self.bonus_totals.iter_mut().find(|(known, _)| *known == bonus) {
                Some((_, total)) => *total = total.saturating_add(score),
                None => self.bonus_totals.push((bonus, score)),
            }
        }
        if self.records.len() == MAX_RECORDS { self.records.remove(0); }
        self.records.push(record);
        self.expires_at = Some(now + LIFETIME_MS);
        records(build, self.kind, &self.records, self.total, &self.bonus_totals, ids)
    }

    /// Adds `amount` healed or blocked for `player`: each completed interval shows `record`. Returns the score earned
    /// and the popup message, empty when no interval completed. Healing pools progress across teammates so multi-target
    /// heals (like El Remedio) do not stack separate bars per player.
    pub fn accumulate(&mut self, build: &Build, player: usize, amount: f32, record: Record, now: u64, ids: &IdTable) -> (i32, Vec<u8>) {
        let bucket = if self.kind == Kind::Heal { 0 } else { player };
        let index = match self.progress.iter().position(|&(known, _)| known == bucket) {
            Some(index) => index,
            None => { self.progress.push((bucket, 0.)); self.progress.len() - 1 }
        };
        let progress = &mut self.progress[index].1;
        *progress += amount;
        let events = (*progress / self.kind.interval()).floor();
        *progress -= events * self.kind.interval();
        let mut frames = Vec::new();
        for _ in 0..events as i32 { frames = self.add(build, record, now, ids); }
        (events as i32 * record.score(build, self.kind), frames)
    }

    /// Ends the popup once its lifetime has passed.
    pub fn tick(&mut self, build: &Build, now: u64, ids: &IdTable) -> Vec<u8> {
        if self.expires_at.is_none_or(|deadline| now < deadline) { return Vec::new(); }
        self.records.clear();
        self.expires_at = None;
        records(build, self.kind, &self.records, self.total, &self.bonus_totals, ids)
    }

    #[cfg(test)]
    pub fn shown(&self) -> &[Record] {
        &self.records
    }
}

/// Replaces the local player's records of `kind` with `records`, oldest first. The HUD shows each record's score and
/// icon and names its bonuses; an empty list ends the popup. `total` counts every record, `bonus_totals` sums their
/// bonuses by type.
pub fn records(build: &Build, kind: Kind, records: &[Record], total: i32, bonus_totals: &[(i32, i32)], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    write(build, &mut w, kind, records, total, bonus_totals);
    w.into_message(build.events.score_feedback)
}

/// A bonus list: `BCShared_ScoreEventTypeBonus` and score pairs.
fn write_bonuses(w: &mut Writer<'_>, bonuses: &[(i32, i32)]) {
    w.uint(bonuses.len() as u32);
    for &(bonus, score) in bonuses {
        w.int(bonus);
        w.int(score);
    }
}

fn write(build: &Build, w: &mut Writer<'_>, kind: Kind, records: &[Record], total: i32, bonus_totals: &[(i32, i32)]) {
    w.uint(records.len() as u32);
    for record in records {
        w.int(kind.native());
        write_bonuses(w, &record.bonuses(kind));
        w.string("");
        w.id(record.target);
        // The popup shows a record's score, its bonuses included; the bonus list names them.
        w.int(record.score(build, kind));
        w.int(1); // One target.
        w.boolean(false);
        w.int(record.source);
        w.i64(record.clock);
        if build.codec == Codec::Season3 { w.boolean(true); }
    }
    // Totals of the type: score, total score, count, then bonus totals.
    w.int(kind.native());
    w.int(total.saturating_mul(kind.score(build)));
    w.int(total.saturating_mul(kind.score(build)).saturating_add(bonus_totals.iter().map(|&(_, score)| score).sum::<i32>()));
    w.int(total);
    write_bonuses(w, bonus_totals);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Id = Id { low: 0x10000, high: 0x100000000 };

    #[test]
    fn a_savior_kill_names_its_bonus_beside_the_streak() {
        let record = Record { target: TARGET, source: 0, clock: 1_000_000, streak: 2, kill_assist: false, savior: true, objective: None };
        assert_eq!(record.bonuses(Kind::Kill), [(KILL_STREAK, 50), (SAVIOR, 50)]);
        assert_eq!(record.score(crate::build::season3(), Kind::Kill), 200);
    }

    #[test]
    fn healing_scores_each_completed_interval_per_teammate() {
        let (build, mut ids) = (crate::build::season3(), IdTable::default());
        ids.add(&[TARGET]);
        let record = Record { target: TARGET, source: 0, clock: 1_000_000, streak: 0, kill_assist: false, savior: false, objective: None };
        let mut popup = Popup::new(Kind::Heal);
        assert_eq!(popup.accumulate(build, 2, 30., record, 0, &ids), (0, Vec::new()));
        assert_eq!(popup.accumulate(build, 3, 25., record, 0, &ids).0, 25, "healing pools across teammates at 50 HP per event");
        let (score, frames) = popup.accumulate(build, 2, 45., Record { savior: true, ..record }, 0, &ids);
        assert_eq!(score, 40, "the 5 left over and 45 complete one interval, with Savior Healing");
        assert_eq!(Kind::Heal.score(crate::build::season2()), 10, "Season 2 scores healing lower");
        assert!(!frames.is_empty());
        assert_eq!(popup.bonus_totals, [(SAVIOR_HEALING, 15)]);
        assert_eq!(Popup::new(Kind::Blocking).accumulate(build, 2, 120., Record { savior: true, ..record }, 0, &ids).0, 50,
            "two blocking events of 10, each with Savior Blocking");
    }

    #[test]
    fn kill_lists_match_the_original_encoders_decoders_and_validators() {
        let kill = Record { target: TARGET, source: 0, clock: 1_000_000, streak: 1, kill_assist: false, savior: false, objective: None };
        let headshot = Record { source: 4, clock: 1_000_500, ..kill };
        let (season2, season3) = (crate::build::season2(), crate::build::season3());
        for (build, kills, expected) in [
            (season2, vec![kill], fixture!("season2-target-score-raw")),
            (season3, vec![kill], fixture!("season3-target-score-raw")),
            (season2, vec![Record { source: 4, ..kill }], fixture!("season2-target-headshot-score-raw")),
            (season3, vec![Record { source: 4, ..kill }], fixture!("season3-target-headshot-score-raw")),
            // Packed bools of later records share the first record's byte.
            (season2, vec![kill, headshot], fixture!("season2-target-score-two-kills-raw")),
            (season3, vec![kill, headshot], fixture!("season3-target-score-two-kills-raw")),
        ] {
            let mut w = Writer::default();
            write(build, &mut w, Kind::Kill, &kills, kills.len() as i32, &[]);
            assert_eq!(w.into_bytes(), expected);
        }
    }

    #[test]
    fn a_streak_kill_carries_its_bonus_as_the_original_codecs_encode_it() {
        let kill = Record { target: TARGET, source: 0, clock: 1_000_000, streak: 4, kill_assist: false, savior: false, objective: None };
        assert_eq!(streak_bonus(4), 150);
        for (build, expected) in [(crate::build::season2(), fixture!("season2-target-score-streak-raw")),
            (crate::build::season3(), fixture!("season3-target-score-streak-raw"))] {
            let mut w = Writer::default();
            write(build, &mut w, Kind::Kill, &[kill], 1, &[(KILL_STREAK, streak_bonus(4))]);
            assert_eq!(w.into_bytes(), expected, "{}", build.app_build_id);
        }
    }

    #[test]
    fn clearing_records_preserves_totals_and_matches_both_original_codecs() {
        for (build, expected) in [(crate::build::season2(), fixture!("season2-target-score-empty-raw")),
            (crate::build::season3(), fixture!("season3-target-score-empty-raw"))] {
            let message = crate::wire::Message::parse(&records(build, Kind::Kill, &[], 1, &[], &IdTable::default())).unwrap();
            assert_eq!(message.opcode, build.events.score_feedback);
            assert_eq!(message.body, expected);
        }
    }

    #[test]
    fn pvp_stat_update_encodes_kills_without_dying_for_each_build() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        for (build, expected_opcode) in [(crate::build::season2(), 21u16), (crate::build::season3(), 24u16)] {
            let mut frames = crate::wire::FrameReader::default();
            frames.push(&pvp_stat_update(build, &mut ids, KILLS_WITHOUT_DYING, 5));
            let last = std::iter::from_fn(|| frames.next_frame().unwrap()).last().unwrap();
            let msg = crate::wire::Message::parse(&last).unwrap();
            assert_eq!(msg.opcode, expected_opcode);
            let mut r = crate::wire::Reader::new(&msg.body);
            assert_eq!(r.uint().unwrap(), 1);
            assert_eq!(r.uint().unwrap(), ids.index(KILLS_WITHOUT_DYING).unwrap());
            assert_eq!(r.uint().unwrap(), 5);
            assert_eq!(r.uint().unwrap(), 0);
            assert_eq!(r.uint().unwrap(), 0);
            r.finish().unwrap();
        }
    }
}
