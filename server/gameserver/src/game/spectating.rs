//! The camera a player who is out for the round has on their living teammates (`RClient_GroupSpectator*`).
//!
//! The client lists its targets itself from the match roster and asks to watch one (S3 339: target, request number).
//! It follows the target once the server repeats the request. With the world's feature switch
//! `spectatorFirstPersonCamera` it looks through the eyes of a soldier by itself, bots included; without it the camera
//! hangs behind them. It reports the view (397: target, on), and the target's client then streams its camera (396:
//! direction, field of view), which only the camera behind a soldier uses.
use crate::{build::Build, wire::{Id, IdTable, Reader, Writer}};

/// What a player watches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watch {
    Teammate { conn: usize, through_eyes: bool },
    /// The planted bomb, once no teammate is left.
    Bomb,
}

impl Watch {
    /// The teammate through whose eyes the player looks.
    pub fn through_eyes_of(self) -> Option<usize> {
        match self { Self::Teammate { conn, through_eyes: true } => Some(conn), _ => None }
    }
}

/// A client's request to watch `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub target: Id,
    number: i32,
}

impl Request {
    pub fn read(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let request = Self { target: r.raw_id()?, number: r.int()? };
        r.finish()?;
        Ok(request)
    }

    /// The server's answer. A null target ends the client's spectating.
    pub fn confirm(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let Some(opcode) = build.events.spectator_target else { return Vec::new() };
        let mut w = Writer::with_ids(ids);
        w.id(self.target);
        w.int(self.number);
        w.into_message(opcode)
    }

    pub fn refuse(self, build: &Build, ids: &IdTable) -> Vec<u8> {
        Self { target: Id::NULL, ..self }.confirm(build, ids)
    }
}

/// Replaces the targets offered beside the teammates. The client offers them only while no teammate can be watched.
pub fn register(build: &Build, targets: &[Id], ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.registered_spectator_targets else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.uint(targets.len() as u32);
    for &target in targets {
        w.id(target);
        w.boolean(true); // Only without a living teammate.
    }
    w.into_message(opcode)
}

/// Makes a spectator pick another target, or stop when none is left.
pub fn next(build: &Build) -> Vec<u8> {
    build.events.next_spectator_target.map_or_else(Vec::new, |opcode| Writer::default().into_message(opcode))
}

/// A client enters or leaves its target's view.
pub fn read_view(body: &[u8]) -> anyhow::Result<(Id, bool)> {
    let mut r = Reader::new(body);
    let view = (r.raw_id()?, r.boolean()?);
    r.finish()?;
    Ok(view)
}

/// Tells a player's client whether to stream its camera.
pub fn stream_camera(build: &Build, player: Id, on: bool, ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.spectator_view else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(player);
    w.boolean(on);
    w.into_message(opcode)
}

/// A watched player's camera for a spectator: three floats and the field of view.
pub fn camera(build: &Build, body: &[u8]) -> Option<Vec<u8>> {
    let (floats, []) = body.as_chunks::<4>() else { return None };
    if floats.len() != 4 || floats.iter().any(|&bytes| !f32::from_le_bytes(bytes).is_finite()) { return None; }
    let mut w = Writer::default();
    w.raw(body);
    Some(w.into_message(build.events.spectator_camera?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    #[test]
    fn a_request_is_answered_with_its_number() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let mut w = Writer::default();
        w.raw_id(LOCAL_PLAYER);
        w.int(3);
        let request = Request::read(&w.into_bytes()).unwrap();
        assert_eq!(request.target, LOCAL_PLAYER);
        let answer = Message::parse(&request.confirm(season3(), &ids)).unwrap();
        assert_eq!((answer.opcode, &answer.body[..]), (339, &[1, 6][..]));
        assert_eq!(Message::parse(&request.refuse(season3(), &ids)).unwrap().body, [0, 6]);
        assert!(request.confirm(season2(), &ids).is_empty(), "the Season 2 event is not known");
        assert!(Request::read(&[1]).is_err());
    }

    #[test]
    fn registered_targets_are_offered_without_a_teammate() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let packet = Message::parse(&register(season3(), &[LOCAL_PLAYER], &ids)).unwrap();
        assert_eq!((packet.opcode, &packet.body[..]), (529, &[1, 1, 1][..]));
        assert_eq!(Message::parse(&register(season3(), &[], &ids)).unwrap().body, [0]);
        assert!(register(season2(), &[], &ids).is_empty(), "the Season 2 event is not known");
    }

    #[test]
    fn only_a_finite_camera_is_passed_on() {
        let body: Vec<u8> = [0.1f32, 1.6, 0., 78.].iter().flat_map(|value| value.to_le_bytes()).collect();
        let packet = Message::parse(&camera(season3(), &body).unwrap()).unwrap();
        assert_eq!((packet.opcode, &packet.body), (396, &body));
        assert!(camera(season3(), &body[..12]).is_none());
        let broken: Vec<u8> = [0f32, f32::NAN, 0., 0.].iter().flat_map(|value| value.to_le_bytes()).collect();
        assert!(camera(season3(), &broken).is_none());
    }
}
