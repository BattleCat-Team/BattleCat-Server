//! One client's packets: its movement, and its reports of the server's packets.

use anyhow::{Context, ensure};

use crate::wire::compact::coder::{PlainReader, Reader};
use crate::wire::compact::movement::{self, COMPLETE, History, Received};
use crate::wire::compact::native;
use crate::wire::{Writer, message};

use super::window::{Passed, Window};
use super::{Features, expand};

pub struct Uplink {
    features: Features,
    table: &'static [u16],
    /// The game's opcode for input batches.
    opcode: u16,
    window: Window,
    /// The newest packet that came as a datagram.
    newest: u32,
    history: History,
    passed: Passed,
}

/// What one packet held: the client's report, and its movement as the game's own message.
#[derive(Debug, Default, PartialEq)]
pub struct Read { pub report: Option<Received>, pub batch: Option<Vec<u8>> }

impl Uplink {
    pub fn new(features: Features, table: &'static [u16], opcode: u16) -> Self {
        Self { features, table, opcode, window: Window::default(), newest: 0, history: History::default(), passed: Passed::default() }
    }

    pub fn window(&self) -> &Window { &self.window }

    /// Reads a packet from a datagram. Late ones hold nothing new and give None.
    pub fn datagram(&mut self, packet: &[u8]) -> anyhow::Result<Option<Read>> {
        let number = self.number(packet)?;
        if number <= self.newest { return Ok(None); }
        let read = self.packet(number, packet, true)?;
        self.newest = number;
        Ok(Some(read))
    }

    /// Reads a packet from the ordered stream, where the client sends movement with actions. It may be older than
    /// datagrams that overtook it.
    pub fn stream(&mut self, packet: &[u8]) -> anyhow::Result<Read> {
        let number = self.number(packet)?;
        self.packet(number, packet, false)
    }

    fn number(&self, packet: &[u8]) -> anyhow::Result<u32> {
        let number = u16::from_le_bytes(packet.get(..2).context("short packet")?.try_into()?);
        let number = expand(number, self.window.newest().max(1));
        ensure!(number != 0 && number < 1 << 31, "bad packet number");
        Ok(number)
    }

    fn packet(&mut self, number: u32, packet: &[u8], datagram: bool) -> anyhow::Result<Read> {
        let back = u32::from(*packet.get(2).context("short packet")?);
        let reference = (back != 0).then(|| number.checked_sub(back).and_then(|newest| self.history.reference(newest))).flatten();
        let body = &packet[3..];
        let read = if self.features.compact {
            let mut r = Reader::new(self.table, body);
            movement::uplink(&mut r, reference.as_ref(), &Default::default()).filter(|_| r.complete())
        } else {
            let mut r = PlainReader::new(body);
            movement::uplink(&mut r, reference.as_ref(), &Default::default()).filter(|_| r.complete())
        };
        let (read, known) = read.context("packet does not match what was received before")?;
        // A datagram that a later packet on the stream overtook may be reported as lost already. It must stay lost, or
        // the client would build on different packets than this side.
        let expected = number > self.window.newest();
        if expected || !datagram { self.window.arrive(number); }
        if let Some(known) = known.filter(|_| datagram && expected) { self.history.add(number, known); }
        let batch = read.message.map(|message| self.batch(&message)).transpose()?;
        Ok(Read { report: read.received, batch })
    }

    /// The game's own batch. A record that builds on one that never came is written out completely.
    fn batch(&mut self, input: &movement::Message) -> anyhow::Result<Vec<u8>> {
        ensure!((1..=64).contains(&input.records.len()), "{} input records", input.records.len());
        let mut w = Writer::default();
        w.i64(input.base);
        w.byte(input.records.len() as u8);
        for record in &input.records {
            let mut state = record.state.clone();
            ensure!(state.sequence >= 0, "negative input sequence");
            let base = state.sequence.wrapping_sub(state.delta as i32);
            if state.delta != 0 && !self.passed.has(base) { native::complete(&mut state); }
            ensure!(state.delta != 0 || state.flags == COMPLETE, "an incomplete record without a base");
            // Input that starts over, as in a new match.
            if record.state.delta == 0 && self.passed.newest.is_some_and(|newest| state.sequence <= newest) { self.passed = Passed::default(); }
            if self.passed.newest.is_none_or(|newest| state.sequence > newest) { self.passed.add(state.sequence, true); }
            native::write(&mut w, input.base, &state, &record.actions, 0x80);
        }
        Ok(message(self.opcode, &w.into_bytes()))
    }
}
