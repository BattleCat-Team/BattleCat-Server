//! What a client was sent just before it closed its connection by itself.
//!
//! A client that cannot use an event drops its connection without naming the event. The log then shows what it got last.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::Outgoing;
use crate::eventlog::EventLog;
use crate::wire::hex;

/// Longer than a round trip: the close arrives that long after the event.
const KEPT: Duration = Duration::from_secs(1);
/// Tells the client to leave, so that a close follows as it should.
const LEAVES: &str = "change-server";

pub struct Recent { conn: usize, connection: quinn::Connection, log: EventLog, sent: Sent }

impl Recent {
    pub fn new(conn: usize, connection: quinn::Connection, log: EventLog) -> Self { Self { conn, connection, log, sent: Sent::default() } }
    pub fn conn(&self) -> usize { self.conn }
    pub fn add(&mut self, event: Outgoing) { self.sent.add(event, Instant::now()); }
}

/// The writer's task ends in several ways, all of which drop it.
impl Drop for Recent {
    fn drop(&mut self) {
        let Some(quinn::ConnectionError::ApplicationClosed(close)) = self.connection.close_reason() else { return };
        if let Some(sent) = self.sent.report(Instant::now()) {
            self.log.event("client-closed-unasked", json!({"conn": self.conn, "code": close.error_code.into_inner(), "sent": sent}));
        }
    }
}

#[derive(Default)]
struct Sent(VecDeque<(Instant, Outgoing)>);

impl Sent {
    fn add(&mut self, event: Outgoing, now: Instant) {
        while self.0.front().is_some_and(|(at, _)| now.duration_since(*at) > KEPT) { self.0.pop_front(); }
        self.0.push_back((now, event));
    }

    /// The events of the last second as `[age in ms, name, hex]`; nothing for a client that was told to leave.
    fn report(&self, now: Instant) -> Option<Vec<Value>> {
        let recent = || self.0.iter().filter(|(at, _)| now.duration_since(*at) <= KEPT);
        if recent().next().is_none() || self.0.iter().any(|(_, (name, _))| *name == LEAVES) { return None; }
        Some(recent().map(|(at, (name, frames))| json!([now.duration_since(*at).as_millis() as u64, name, hex::encode(frames)])).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_unasked_close_reports_the_last_second() {
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let mut sent = Sent::default();
        assert_eq!(sent.report(start), None, "nothing was sent");
        sent.add(("remote-player", vec![1].into()), start);
        sent.add(("remote-use", vec![2, 255].into()), after(900));
        assert_eq!(sent.report(after(1100)), Some(vec![json!([200, "remote-use", "02ff"])]));
        sent.add(("match-state", vec![3].into()), after(1950));
        assert_eq!(sent.0.len(), 1, "older events are dropped");
        sent.add((LEAVES, vec![4].into()), after(1960));
        assert_eq!(sent.report(after(2000)), None);
    }
}
