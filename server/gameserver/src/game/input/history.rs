//! Received S3 state fields, retained independently of which players already see the owner.

use std::collections::BTreeMap;

use super::Batch;

/// A bounded window around S3's 2046-record sequence reconstruction range.
const RECORD_LIMIT: usize = 2048;

/// Flags 1, 2, 4, 16, 8 and 32, in native wire order. Health is authoritative;
/// actions are transient and are never inherited from a delta base.
pub(super) type Parts = [Option<Vec<u8>>; 6];

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Delta {
    pub sequence: i32,
    pub base: Option<i32>,
    pub parts: Parts,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    records: BTreeMap<i32, Delta>,
}

impl History {
    /// The caller commits only completely decoded batches, including retransmitted bases.
    pub fn observe(&mut self, batch: &Batch) {
        for record in &batch.states {
            let mut saved = match self.records.get(&record.sequence) {
                Some(previous) => {
                    if previous.parts.iter().all(Option::is_some) { continue; }
                    let mut saved = previous.clone();
                    for (part, received) in saved.parts.iter_mut().zip(&record.parts) {
                        if part.is_none() { *part = received.clone(); }
                    }
                    saved
                }
                None => record.clone(),
            };
            if let Some(parts) = self.resolve(&saved) {
                saved.parts = parts.map(Some);
                saved.base = None;
            }
            self.records.insert(record.sequence, saved);
            while self.records.len() > RECORD_LIMIT { self.records.pop_first(); }
        }
    }

    pub(super) fn state(&self, sequence: i32) -> Option<[Vec<u8>; 6]> {
        self.resolve_with_fallback(self.records.get(&sequence)?, true)
    }

    fn resolve(&self, record: &Delta) -> Option<[Vec<u8>; 6]> {
        self.resolve_with_fallback(record, false)
    }

    fn resolve_with_fallback(&self, record: &Delta, fallback: bool) -> Option<[Vec<u8>; 6]> {
        let mut parts = record.parts.clone();
        let mut base = record.base;
        while parts.iter().any(Option::is_none) {
            let target = base?;
            let earlier = self.records.get(&target)
                .or_else(|| fallback.then(|| self.records.range(..target).next_back().map(|(_, record)| record)).flatten())?;
            for (part, inherited) in parts.iter_mut().zip(&earlier.parts) {
                if part.is_none() { *part = inherited.clone(); }
            }
            // Decoding requires a positive delta, so each base strictly precedes this record.
            base = earlier.base;
        }
        Some(parts.map(|part| part.expect("resolved input field")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::season3, game::{input, world::LOCAL_PLAYER}, wire::Message};

    fn captured() -> Batch {
        let event = Message::parse(&fixture!("season3-partial-record-input")).unwrap();
        input::decode(season3(), &event.body, LOCAL_PLAYER, None).unwrap()
    }

    #[test]
    fn a_late_base_resolves_an_earlier_received_delta_and_cannot_be_overwritten() {
        let batch = captured();
        let (full, partial) = (batch.states[0].clone(), batch.states[1].clone());
        let mut history = History::default();
        history.observe(&Batch { states: vec![partial.clone()], ..Batch::default() });
        assert!(history.state(partial.sequence).is_none());
        history.observe(&Batch { states: vec![full.clone()], ..Batch::default() });
        let expected = history.state(partial.sequence).unwrap();
        let mut conflicting = full;
        conflicting.parts[2] = Some(vec![0; 12]);
        history.observe(&Batch { states: vec![conflicting], ..Batch::default() });
        assert_eq!(history.state(partial.sequence).unwrap(), expected);
    }

    #[test]
    fn a_complete_retransmission_can_fill_a_missing_same_sequence_base() {
        let batch = captured();
        let full = batch.states[0].clone();
        let mut partial = full.clone();
        partial.base = Some(partial.sequence - 1); partial.parts[2] = None;
        let mut history = History::default();
        history.observe(&Batch { states: vec![partial], ..Batch::default() });
        assert!(history.state(full.sequence).is_none());
        history.observe(&Batch { states: vec![full.clone()], ..Batch::default() });
        assert!(history.state(full.sequence).is_some());
    }

    #[test]
    fn the_history_remains_bounded_without_losing_the_inherited_first_state() {
        let full = captured().states.remove(0);
        let mut history = History::default();
        history.observe(&Batch { states: vec![full.clone()], ..Batch::default() });
        let expected = history.state(full.sequence).unwrap();
        let last = full.sequence + RECORD_LIMIT as i32 + 10;
        for sequence in full.sequence + 1..=last {
            let delta = Delta { sequence, base: Some(sequence - 1), parts: std::array::from_fn(|_| None) };
            history.observe(&Batch { states: vec![delta], ..Batch::default() });
        }
        assert_eq!(history.records.len(), RECORD_LIMIT);
        assert!(!history.records.contains_key(&full.sequence));
        assert_eq!(history.state(last).unwrap(), expected);
    }

    #[test]
    fn a_missing_intermediate_record_falls_back_to_the_nearest_earlier_state() {
        let full = captured().states.remove(0);
        let mut history = History::default();
        history.observe(&Batch { states: vec![full.clone()], ..Batch::default() });
        let expected = history.state(full.sequence).unwrap();
        // Record full.sequence + 1 is lost/rejected; full.sequence + 2 deltas against it with a new position.
        let mut after_gap = Delta {
            sequence: full.sequence + 2,
            base: Some(full.sequence + 1),
            parts: std::array::from_fn(|_| None),
        };
        let moved = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        after_gap.parts[2] = Some(moved.clone());
        history.observe(&Batch { states: vec![after_gap], ..Batch::default() });
        let resolved = history.state(full.sequence + 2).unwrap();
        assert_eq!(resolved[2], moved, "fresh fields come from the newer record");
        assert_eq!(resolved[0], expected[0], "missing base falls back to the nearest earlier state");
        assert_eq!(resolved[5], expected[5]);
    }
}
