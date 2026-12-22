//! Connects a session's queues and streams with its movement packets (`netcode`).

use std::sync::{Arc, Mutex};

use serde_json::json;
use tokio::sync::Notify;
use tokio::sync::mpsc::Receiver;

use super::Outgoing;
use crate::build::Build;
use crate::eventlog::EventLog;
use crate::keel;
use crate::netcode::{Downlink, Features, Note, PACKET_STREAM_HEADER, Uplink, Window};
use crate::wire::compact::movement::Received;
use crate::wire::{FrameReader, Message, Reader, lz4};

/// What the reader tells the writer.
#[derive(Default)]
struct News { window: Mutex<(Window, Vec<Received>)>, waiting: Notify }

/// The writer's end.
pub struct Packets {
    connection: quinn::Connection,
    build: &'static Build,
    downlink: Downlink,
    news: Arc<News>,
    /// Datagrams sent on this connection; Keel drops one whose number is not above the last.
    sent: u64,
}

/// The reader's end.
pub struct Incoming {
    pub datagrams: Receiver<Vec<u8>>,
    uplink: Uplink,
    news: Arc<News>,
}

pub fn open(connection: &quinn::Connection, datagrams: Receiver<Vec<u8>>, features: Features, build: &'static Build) -> (Packets, Incoming) {
    let news = Arc::new(News::default());
    let table = crate::netcode::table();
    (Packets { connection: connection.clone(), build, downlink: Downlink::new(features, table), news: news.clone(), sent: 0 },
        Incoming { datagrams, uplink: Uplink::new(features, table, build.events.input_batch), news })
}

impl Incoming {
    /// Reads a datagram; the client's movement in it comes back as the game's own frame.
    pub fn datagram(&mut self, conn: usize, datagram: &[u8], log: &EventLog) -> Option<Vec<u8>> {
        let read = keel::datagram_payload(datagram, crate::netcode::STREAM_TYPE).map_or(Ok(None), |packet| self.uplink.datagram(packet));
        match read {
            Ok(read) => read.and_then(|read| self.take(read)),
            Err(error) => {
                log.event("packet-unreadable", json!({"conn": conn, "error": format!("{error:#}"), "hex": crate::wire::hex::encode(datagram)}));
                None
            }
        }
    }

    /// Reads a packet the client sent on the ordered stream because it holds actions.
    pub fn ordered(&mut self, packet: &[u8]) -> anyhow::Result<Option<Vec<u8>>> {
        let read = self.uplink.stream(packet)?;
        Ok(self.take(read))
    }

    fn take(&self, read: crate::netcode::Read) -> Option<Vec<u8>> {
        {
            let mut news = self.news.window.lock().expect("packet news");
            news.0 = self.uplink.window().clone();
            news.1.extend(read.report);
        }
        self.news.waiting.notify_one();
        read.batch
    }
}

impl Packets {
    pub async fn news(&self) { self.news.waiting.notified().await }

    /// Takes the client's reports: what arrived, and what has to go again.
    pub fn take_news(&mut self) {
        let mut news = self.news.window.lock().expect("packet news");
        for report in news.1.drain(..) { self.downlink.received(&report); }
        self.downlink.report(&news.0);
    }

    pub fn is_empty(&self) -> bool { self.downlink.is_empty() }
    pub fn waits(&self) -> bool { self.downlink.waits() }
    pub fn probe(&mut self) { if self.downlink.waits() { self.downlink.probe(); } }

    /// Sends the queued movement and acknowledgements in datagrams, and encodes everything else for the stream.
    pub fn write(&mut self, events: &[Outgoing], encoder: &mut lz4::StreamEncoder, wire: &mut Vec<u8>, log: &EventLog) {
        self.take_news();
        let (mut bytes, mut notes) = (Vec::new(), Vec::new());
        for (name, frames) in events {
            if matches!(frames.note, Some(Note::Resets(_) | Note::Creates(..))) && !self.downlink.is_empty() {
                // The soldier's movement from before the event still counts until then.
                self.close(&mut bytes, &mut notes, encoder, wire);
                self.send(wire, log);
            }
            let mut frame: &[u8] = frames;
            if frames.movement.is_some() { frame = &frames[..frames.announced]; }
            else if *name == "practice-input-checkpoint" {
                if let Some((player, sequence)) = plain_acknowledgement(self.build, frames) {
                    self.close(&mut bytes, &mut notes, encoder, wire);
                    self.downlink.acknowledge(player, sequence);
                    continue;
                }
                notes.push(Note::Acknowledges);
            }
            if !frame.is_empty() {
                bytes.extend_from_slice(frame);
                if let Some(note) = frames.note { notes.push(note); }
                if announces(self.build, frame) || (frames.note.is_none() && frames.movement.is_none() && name.starts_with("remote-")) { notes.push(Note::Announces); }
            }
            if let Some(movement) = &frames.movement {
                self.close(&mut bytes, &mut notes, encoder, wire);
                self.downlink.movement(movement);
            }
        }
        self.close(&mut bytes, &mut notes, encoder, wire);
        if !bytes.is_empty() { encoder.encode(&bytes, wire); }
        self.send(wire, log);
    }

    /// Ends a run of stream events that packets must not overtake.
    fn close(&mut self, bytes: &mut Vec<u8>, notes: &mut Vec<Note>, encoder: &mut lz4::StreamEncoder, wire: &mut Vec<u8>) {
        if let Some(control) = self.downlink.stream(notes) {
            encoder.encode(bytes, wire);
            lz4::control(&[&[0], control.as_slice()].concat(), wire);
            bytes.clear();
            notes.clear();
        }
    }

    fn send(&mut self, wire: &mut Vec<u8>, log: &EventLog) {
        let mut most = self.connection.max_datagram_size().unwrap_or(0).saturating_sub(PACKET_STREAM_HEADER);
        for _ in 0..4 {
            let (packets, oversized) = self.downlink.packets(most);
            for group in oversized { lz4::control(&[&[1], group.as_slice()].concat(), wire); }
            let mut refused = false;
            for packet in packets {
                self.sent += 1;
                let datagram = keel::datagram(crate::netcode::STREAM_TYPE, self.sent, &packet);
                match self.connection.send_datagram(datagram.into()) {
                    Ok(()) => {}
                    Err(quinn::SendDatagramError::TooLarge) => refused = true,
                    Err(_) => return,
                }
            }
            if !refused { return; }
            log.event("packet-too-large", json!({"conn": self.connection.stable_id(), "most": most}));
            self.downlink.unsent();
            most /= 2;
        }
    }

    pub fn statistics(&mut self) -> serde_json::Value {
        let counts = std::mem::take(&mut self.downlink.counts);
        json!({"sent": counts.packets, "bytes": counts.bytes, "lost": counts.lost, "again": counts.again})
    }
}

/// The player and sequence of an acknowledgement that says nothing else.
fn plain_acknowledgement(build: &Build, frames: &[u8]) -> Option<(u32, i32)> {
    let message = Message::parse(frames).ok().filter(|message| message.opcode == build.events.input_ack)?;
    let mut r = Reader::new(&message.body);
    let (player, sequence, _) = (r.uint().ok()?, r.int().ok()?, r.i64().ok()?);
    (r.rest() == [0, 0, 0]).then_some((player, sequence))
}

/// Whether frames name IDs for the first time.
fn announces(build: &Build, frames: &[u8]) -> bool {
    let mut reader = FrameReader::default();
    reader.push(frames);
    while let Ok(Some(frame)) = reader.next_frame() {
        if Message::parse(&frame).is_ok_and(|message| message.opcode == build.events.id_table) { return true; }
    }
    false
}
