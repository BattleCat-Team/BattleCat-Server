//! Native score records (kills, damage assists) for the existing score-event HUD.

use crate::{build::{Build, Codec}, wire::{Id, IdTable, Writer}};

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

/// The score event type a popup lists, with its `ScoreData.myScore` (`score_data.juice`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Kind {
    #[default]
    Kill,
    DamageAssist,
}

impl Kind {
    /// `BCShared_ScoreEventType`.
    fn native(self) -> i32 {
        match self {
            Kind::Kill => 1,
            Kind::DamageAssist => 2,
        }
    }

    pub fn score(self) -> i32 {
        match self {
            Kind::Kill => 100,
            Kind::DamageAssist => 50,
        }
    }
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
}

impl Record {
    /// `BCShared_ScoreEventTypeBonus` and score pairs.
    fn bonuses(&self) -> Vec<(i32, i32)> {
        let streak = streak_bonus(self.streak);
        (streak > 0).then_some((KILL_STREAK, streak)).into_iter().chain(self.kill_assist.then_some((KILL_ASSIST, 0))).collect()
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
}

impl Popup {
    pub fn new(kind: Kind) -> Self {
        Self { kind, ..Self::default() }
    }

    /// Shows `record` with the records still on screen; each record restarts the lifetime.
    pub fn add(&mut self, build: &Build, record: Record, now: u64, ids: &IdTable) -> Vec<u8> {
        self.total = self.total.saturating_add(1);
        for (bonus, score) in record.bonuses() {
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
    write(build.codec, &mut w, kind, records, total, bonus_totals);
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

fn write(codec: Codec, w: &mut Writer<'_>, kind: Kind, records: &[Record], total: i32, bonus_totals: &[(i32, i32)]) {
    w.uint(records.len() as u32);
    for record in records {
        w.int(kind.native());
        write_bonuses(w, &record.bonuses());
        w.string("");
        w.id(record.target);
        // The popup shows a record's score, its bonuses included; the bonus list names them.
        w.int(kind.score() + streak_bonus(record.streak));
        w.int(1); // One target.
        w.boolean(false);
        w.int(record.source);
        w.i64(record.clock);
        if codec == Codec::Season3 { w.boolean(true); }
    }
    // Totals of the type: score, total score, count, then bonus totals.
    w.int(kind.native());
    w.int(total.saturating_mul(kind.score()));
    w.int(total.saturating_mul(kind.score()).saturating_add(bonus_totals.iter().map(|&(_, score)| score).sum::<i32>()));
    w.int(total);
    write_bonuses(w, bonus_totals);
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Id = Id { low: 0x10000, high: 0x100000000 };

    #[test]
    fn kill_lists_match_the_original_encoders_decoders_and_validators() {
        let kill = Record { target: TARGET, source: 0, clock: 1_000_000, streak: 1, kill_assist: false };
        let headshot = Record { source: 4, clock: 1_000_500, ..kill };
        for (codec, kills, expected) in [
            (Codec::Season2, vec![kill], fixture!("season2-target-score-raw")),
            (Codec::Season3, vec![kill], fixture!("season3-target-score-raw")),
            (Codec::Season2, vec![Record { source: 4, ..kill }], fixture!("season2-target-headshot-score-raw")),
            (Codec::Season3, vec![Record { source: 4, ..kill }], fixture!("season3-target-headshot-score-raw")),
            // Packed bools of later records share the first record's byte.
            (Codec::Season2, vec![kill, headshot], fixture!("season2-target-score-two-kills-raw")),
            (Codec::Season3, vec![kill, headshot], fixture!("season3-target-score-two-kills-raw")),
        ] {
            let mut w = Writer::default();
            write(codec, &mut w, Kind::Kill, &kills, kills.len() as i32, &[]);
            assert_eq!(w.into_bytes(), expected);
        }
    }

    #[test]
    fn a_streak_kill_carries_its_bonus_as_the_original_codecs_encode_it() {
        let kill = Record { target: TARGET, source: 0, clock: 1_000_000, streak: 4, kill_assist: false };
        assert_eq!(streak_bonus(4), 150);
        for (codec, expected) in [(Codec::Season2, fixture!("season2-target-score-streak-raw")),
            (Codec::Season3, fixture!("season3-target-score-streak-raw"))] {
            let mut w = Writer::default();
            write(codec, &mut w, Kind::Kill, &[kill], 1, &[(KILL_STREAK, streak_bonus(4))]);
            assert_eq!(w.into_bytes(), expected, "{codec:?}");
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
}
