//! Which of the other side's packets arrived.

use crate::wire::compact::movement::{ALL, Received};

/// How many packets back a report reaches.
pub const REACH: u32 = 512;
/// A run this long continues in the next byte.
const LONG: u8 = 254;

#[derive(Debug, Clone, Default)]
pub struct Window { newest: u32, arrived: std::collections::VecDeque<bool> }

impl Window {
    pub fn newest(&self) -> u32 { self.newest }

    /// Notes packet `number`; false if it was there already or is too old to tell.
    pub fn arrive(&mut self, number: u32) -> bool {
        if number > self.newest {
            for _ in 0..(number - self.newest).min(REACH) - 1 { self.arrived.push_front(false); }
            self.arrived.push_front(true);
            self.arrived.truncate(REACH as usize);
            self.newest = number;
            return true;
        }
        self.arrived.get_mut((self.newest - number) as usize).is_some_and(|arrived| !std::mem::replace(arrived, true))
    }

    /// The runs of packets before the newest one, alternately arrived and missing, back to packet `known`, about which
    /// the other side has a report already. The last run has no end.
    pub fn report(&self, known: u32) -> Received {
        let mut runs = Vec::new();
        let (mut arrived, mut length) = (true, 0u32);
        for number in self.arrived.iter().take((self.newest - known.min(self.newest)) as usize).skip(1) {
            if *number != arrived {
                while length >= u32::from(LONG) { runs.push(LONG); length -= u32::from(LONG); }
                runs.push(length as u8);
                (arrived, length) = (*number, 0);
            }
            length += 1;
        }
        runs.push(ALL);
        Received { newest: self.newest as u16, runs }
    }
}

/// The newest record of one sender that reached the game, and which of the 64 before it did. The game can only build a
/// record on one it has.
#[derive(Debug, Clone, Copy, Default)]
pub struct Passed { pub newest: Option<i32>, counts: bool, before: u64 }

impl Passed {
    /// Starts after `sequence`, which itself is no record.
    #[cfg(test)]
    pub fn after(sequence: i32) -> Self { Self { newest: Some(sequence), counts: false, before: 0 } }

    /// Notes a newer record; one made up here does not count as something to build on.
    pub fn add(&mut self, sequence: i32, counts: bool) {
        if let Some(newest) = self.newest {
            let step = sequence.wrapping_sub(newest);
            self.before = if step >= 64 { 0 } else { self.before << step | u64::from(self.counts) << (step - 1) };
        }
        (self.newest, self.counts) = (Some(sequence), counts);
    }

    pub fn has(&self, sequence: i32) -> bool {
        self.newest.is_some_and(|newest| match i64::from(newest) - i64::from(sequence) {
            0 => self.counts,
            back @ 1..=64 => self.before >> (back - 1) & 1 != 0,
            _ => false,
        })
    }
}

/// Reads a report: whether the packet `back` before the newest arrived.
pub fn arrived(runs: &[u8], back: u32) -> bool {
    let (mut left, mut arrived) = (back, true);
    if back == 0 { return true; }
    left -= 1;
    for &run in runs {
        if run == ALL { return arrived; }
        if left < u32::from(run) { return arrived; }
        left -= u32::from(run);
        if run != LONG { arrived = !arrived; }
    }
    arrived
}
