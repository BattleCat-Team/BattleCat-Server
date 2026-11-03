//! Native Kill score records for the existing score-event HUD.

use crate::{build::{Build, Codec}, wire::{Id, IdTable, Writer}};

/// `ScoreData.myLifeTimeEvent` of Kill: kills within this time merge into one popup.
pub const LIFETIME_MS: u64 = 4_000;
/// The client decodes at most this many records per list.
pub const MAX_RECORDS: usize = 0x2000;

/// One kill in the popup. `source` is a `BCShared_EventSourceType` value that selects its
/// icon (0 = None, the plain Kill icon).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Kill {
    pub target: Id,
    pub source: i32,
    pub clock: i64,
}

/// The local player's Kill popup: kills within the lifetime stack in kill order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Popup {
    kills: Vec<Kill>,
    total: i32,
    expires_at: Option<u64>,
}

impl Popup {
    /// Shows `kill` with the kills still on screen; each kill restarts the lifetime.
    pub fn add(&mut self, build: &Build, kill: Kill, now: u64, ids: &IdTable) -> Vec<u8> {
        self.total = self.total.saturating_add(1);
        if self.kills.len() == MAX_RECORDS { self.kills.remove(0); }
        self.kills.push(kill);
        self.expires_at = Some(now + LIFETIME_MS);
        kills(build, &self.kills, self.total, ids)
    }

    /// Ends the popup once its lifetime has passed.
    pub fn tick(&mut self, build: &Build, now: u64, ids: &IdTable) -> Vec<u8> {
        if self.expires_at.is_none_or(|deadline| now < deadline) { return Vec::new(); }
        self.kills.clear();
        self.expires_at = None;
        kills(build, &self.kills, self.total, ids)
    }

    #[cfg(test)]
    pub fn shown(&self) -> &[Kill] {
        &self.kills
    }
}

/// Replaces the local player's Kill records with `kills`, oldest first. The HUD sums their
/// scores and shows each icon; an empty list ends the popup. `total` counts every kill.
pub fn kills(build: &Build, kills: &[Kill], total: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    write(build.codec, &mut w, kills, total);
    w.into_message(build.events.score_feedback)
}

fn write(codec: Codec, w: &mut Writer<'_>, kills: &[Kill], total: i32) {
    w.uint(kills.len() as u32);
    for kill in kills {
        w.int(1); // Kill.
        w.uint(0); // Bonuses.
        w.string("");
        w.id(kill.target);
        w.int(100); // Native Kill score.
        w.int(1); // One victim.
        w.boolean(false);
        w.int(kill.source);
        w.i64(kill.clock);
        if codec == Codec::Season3 { w.boolean(true); }
    }
    w.int(1); // Kill totals.
    w.int(total.saturating_mul(100));
    w.int(total.saturating_mul(100));
    w.int(total);
    w.uint(0); // Bonus totals.
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: Id = Id { low: 0x10000, high: 0x100000000 };

    #[test]
    fn kill_lists_match_the_original_encoders_decoders_and_validators() {
        let kill = Kill { target: TARGET, source: 0, clock: 1_000_000 };
        let headshot = Kill { source: 4, clock: 1_000_500, ..kill };
        for (codec, kills, expected) in [
            (Codec::Season2, vec![kill], fixture!("season2-target-score-raw")),
            (Codec::Season3, vec![kill], fixture!("season3-target-score-raw")),
            (Codec::Season2, vec![Kill { source: 4, ..kill }], fixture!("season2-target-headshot-score-raw")),
            (Codec::Season3, vec![Kill { source: 4, ..kill }], fixture!("season3-target-headshot-score-raw")),
            // Packed bools of later records share the first record's byte.
            (Codec::Season2, vec![kill, headshot], fixture!("season2-target-score-two-kills-raw")),
            (Codec::Season3, vec![kill, headshot], fixture!("season3-target-score-two-kills-raw")),
        ] {
            let mut w = Writer::default();
            write(codec, &mut w, &kills, kills.len() as i32);
            assert_eq!(w.into_bytes(), expected);
        }
    }

    #[test]
    fn clearing_records_preserves_totals_and_matches_both_original_codecs() {
        for (build, expected) in [(crate::build::season2(), fixture!("season2-target-score-empty-raw")),
            (crate::build::season3(), fixture!("season3-target-score-empty-raw"))] {
            let message = crate::wire::Message::parse(&kills(build, &[], 1, &IdTable::default())).unwrap();
            assert_eq!(message.opcode, build.events.score_feedback);
            assert_eq!(message.body, expected);
        }
    }
}
