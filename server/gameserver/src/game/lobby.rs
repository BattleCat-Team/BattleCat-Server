//! The proxy owns the ballot; this menu member only renders its snapshot and forwards votes.
use std::time::{Duration, Instant};

use anyhow::ensure;
use serde::Deserialize;

use crate::build::Build;
use crate::wire::{Id, IdTable, Reader, Writer};
use super::match_info::{self, GameModeState};
use super::playlists::{self, Definition};

#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase { Waiting, Voting, Ready }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    map_id: Id,
    mode_id: Id,
    item_index: i32,
    votes: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    map: Id,
    mode: Id,
    #[serde(default)]
    variant: i32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    playlist: Definition,
    selected: Option<Selection>,
    state: Phase,
    duration_ms: u64,
    remaining_ms: u64,
    winner: Option<usize>,
    candidates: Vec<Candidate>,
}

impl Snapshot {
    pub fn validate(&self, build: &Build) -> anyhow::Result<()> {
        self.playlist.validate(build)?;
        ensure!((1..=3).contains(&self.candidates.len()) && self.candidates[0].mode_id != Id::NULL, "invalid ballot");
        ensure!(self.duration_ms <= 120_000 && self.remaining_ms <= self.duration_ms, "invalid ballot clock");
        ensure!(match self.state {
            Phase::Ready => self.winner.is_some_and(|i| i < self.candidates.len()),
            _ => self.winner.is_none(),
        }, "invalid ballot winner");
        for (i, item) in self.candidates.iter().enumerate() {
            let random = item.map_id == build.matchmaking.random_vote_id && item.mode_id == Id::NULL && item.item_index == -1;
            ensure!((random || (0..256).contains(&item.item_index)) && (0..=12).contains(&item.votes)
                && !self.candidates[..i].iter().any(|other| other.item_index == item.item_index), "invalid ballot item");
            if random { continue; }
            ensure!(self.playlist.items.get(item.item_index as usize)
                .is_some_and(|m| m.map == item.map_id && m.mode == item.mode_id), "ballot item does not match its frozen playlist");
        }
        ensure!(match &self.selected {
            Some(selected) => self.state == Phase::Ready && self.playlist.items.iter().any(|m|
                (m.map, m.mode, m.variant) == (selected.map, selected.mode, selected.variant)),
            None => self.state != Phase::Ready,
        }, "invalid selected map/mode");
        Ok(())
    }

    /// The selected mode, or the first candidate's, and its variant.
    fn mode(&self) -> (Id, i32) {
        self.selected.as_ref().map_or_else(|| {
            let item = &self.playlist.items[self.candidates[0].item_index as usize];
            (item.mode, item.variant)
        }, |s| (s.mode, s.variant))
    }

    fn packet(&self, build: &Build, ids: &IdTable, remaining: Duration) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.uint(self.candidates.len() as u32);
        for item in &self.candidates {
            w.id(item.map_id);
            w.id(item.mode_id);
            w.int(item.item_index);
            w.int(item.votes);
        }
        w.id(self.playlist.id);
        w.i64(remaining.as_millis() as i64);
        w.into_message(build.events.map_ballot)
    }
}

pub struct Vote { pub map: Id, pub mode: Id, pub item_index: i32 }

pub fn vote(build: &Build, body: &[u8]) -> anyhow::Result<Vote> {
    let mut r = Reader::new(body);
    let vote = Vote { map: r.raw_id()?, mode: r.raw_id()?, item_index: r.int()? };
    r.finish()?;
    let random = vote.map == build.matchmaking.random_vote_id && vote.mode == Id::NULL && vote.item_index == -1;
    ensure!(random || (vote.map != Id::NULL && vote.mode != Id::NULL && (0..256).contains(&vote.item_index)), "invalid map vote");
    Ok(vote)
}

#[derive(Default)]
pub struct Frontend {
    snapshot: Option<(Snapshot, Instant)>,
    announced: Option<Definition>,
    last_mode: Option<(Id, i32)>,
}

impl Frontend {
    pub fn update(&mut self, snapshot: Option<Snapshot>) {
        if let Some(snapshot) = &snapshot { self.last_mode = Some(snapshot.mode()); }
        self.snapshot = snapshot.map(|s| (s, crate::game::time::now()));
    }

    pub fn menu(&self, base: &[Definition]) -> Vec<Definition> {
        let mut definitions = base.to_vec();
        if let Some((snapshot, _)) = &self.snapshot {
            if let Some(old) = definitions.iter_mut().find(|p| p.id == snapshot.playlist.id) {
                *old = snapshot.playlist.clone();
            } else { definitions.push(snapshot.playlist.clone()); }
        }
        definitions
    }

    pub fn frames(&mut self, build: &Build, ids: &mut IdTable, base: &[Definition]) -> Vec<u8> {
        let definitions = self.menu(base);
        let lists = playlists::offered(&definitions);
        let changed = self.snapshot.as_ref().map(|(s, _)| &s.playlist) != self.announced.as_ref();
        let mut frames = Vec::new();
        if changed {
            frames.extend(super::events::announce(build, ids, &playlists::ids(&lists)));
            frames.extend(playlists::event(build.events.playlists, build.codec, &lists, ids));
            self.announced = self.snapshot.as_ref().map(|(s, _)| s.playlist.clone());
        }
        let Some((snapshot, received)) = &self.snapshot else {
            if let Some((mode, variant)) = self.last_mode {
                let mode = build.matchmaking.mode(mode, variant).expect("validated lobby mode");
                frames.extend(super::events::announce(build, ids, &match_info::lobby_ids(mode, None)));
                frames.extend(match_info::lobby(build, ids, mode, None, &[]));
            }
            frames.extend(match_info::game_mode_state(build, GameModeState::Lobby, Duration::ZERO, Duration::ZERO));
            frames.extend(winner(build, None));
            return frames;
        };
        let duration = Duration::from_millis(snapshot.duration_ms);
        let remaining = Duration::from_millis(snapshot.remaining_ms).saturating_sub(crate::game::time::since(*received));
        let state = if snapshot.state == Phase::Waiting { GameModeState::Lobby } else { GameModeState::WaitingForPlayers };
        let (mode, variant) = snapshot.mode();
        let mode = build.matchmaking.mode(mode, variant).expect("validated lobby mode");
        let map = snapshot.selected.as_ref().map(|s| build.matchmaking.maps.iter().find(|m| m.id == s.map).expect("validated lobby map"));
        let mut wanted = match_info::lobby_ids(mode, map);
        wanted.push(snapshot.playlist.id);
        wanted.extend(snapshot.candidates.iter().flat_map(|c| [c.map_id, c.mode_id]));
        frames.extend(super::events::announce(build, ids, &wanted));
        frames.extend(snapshot.packet(build, ids, remaining));
        frames.extend(winner(build, snapshot.winner));
        let teams = &lists.iter().find(|p| p.uid == snapshot.playlist.id).expect("lobby playlist").teams;
        frames.extend(match_info::lobby(build, ids, mode, map, teams));
        frames.extend(match_info::game_mode_state(build, state, duration, duration.saturating_sub(remaining)));
        frames
    }
}

fn winner(build: &Build, index: Option<usize>) -> Vec<u8> {
    let Some(event) = build.events.map_vote_winner else { return Vec::new(); };
    let mut w = Writer::default();
    w.int(index.map_or(-1, |i| i as i32));
    w.into_message(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::wire::{Message, hex};

    #[test]
    fn lobby_updates_publish_the_selected_map_and_restore_private_capacity_overrides() {
        fn messages(frames: Vec<u8>) -> Vec<Message> {
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&frames);
            let mut messages = Vec::new();
            while let Some(frame) = reader.next_frame().unwrap() { messages.push(Message::parse(&frame).unwrap()); }
            messages
        }
        for build in [season2(), season3()] {
            let base = playlists::defaults(build);
            let mut definition = base.iter().find(|p| p.key == "tdm").unwrap().clone();
            definition.maximum_players = 4;
            let item = &definition.items[0];
            let (map, mode) = (item.map, item.mode);
            let snapshot = |ready: bool| Snapshot { playlist: definition.clone(), selected: ready.then_some(Selection { map, mode, variant: 0 }),
                state: if ready { Phase::Ready } else { Phase::Voting }, duration_ms: 25_000,
                remaining_ms: if ready { 0 } else { 20_000 }, winner: ready.then_some(0),
                candidates: vec![Candidate { map_id: map, mode_id: mode, item_index: 0, votes: 1 }] };
            let mut frontend = Frontend::default();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL]);
            let pending = snapshot(false);
            pending.validate(build).unwrap();
            frontend.update(Some(pending));
            let first = messages(frontend.frames(build, &mut ids, &base));
            assert!(first.iter().any(|m| m.opcode == build.events.playlists));
            assert_eq!(frontend.menu(&base).iter().find(|p| p.key == "tdm").unwrap().maximum_players, 4);
            assert_eq!(base.iter().find(|p| p.key == "tdm").unwrap().maximum_players, 12);
            let selected = snapshot(true);
            selected.validate(build).unwrap();
            frontend.update(Some(selected));
            let finished = messages(frontend.frames(build, &mut ids, &base));
            assert!(!finished.iter().any(|m| m.opcode == build.events.playlists), "votes do not resend the playlist catalog");
            let mode = build.matchmaking.modes.iter().find(|m| m.id == mode).unwrap();
            let map = build.matchmaking.maps.iter().find(|m| m.id == map).unwrap();
            let teams = [playlists::TeamLayout { name: "Alpha", capacity: 2, bots: &[] }, playlists::TeamLayout { name: "Bravo", capacity: 2, bots: &[] }];
            let expected = Message::parse(&match_info::lobby(build, &ids, mode, Some(map), &teams)).unwrap();
            assert_eq!(finished.iter().find(|m| m.opcode == build.events.match_info).unwrap().body, expected.body);
            frontend.update(None);
            let cleared = messages(frontend.frames(build, &mut ids, &base));
            assert!(cleared.iter().any(|m| m.opcode == build.events.playlists));
            let expected = Message::parse(&match_info::lobby(build, &ids, mode, None, &[])).unwrap();
            assert_eq!(cleared.iter().find(|m| m.opcode == build.events.match_info).unwrap().body, expected.body);
            assert_eq!(frontend.menu(&base), base);
        }
    }

    #[test]
    fn map_ballots_votes_and_random_choices_match_original_encoders_decoders_and_validators() {
        for (build, ballot, normal, random) in [
            (season2(), fixture!("season2-map-ballot"), fixture!("season2-map-vote"), fixture!("season2-map-random")),
            (season3(), fixture!("season3-map-ballot"), fixture!("season3-map-vote"), fixture!("season3-map-random")),
        ] {
            let catalog = &build.matchmaking;
            let mode = catalog.modes.iter().find(|m| m.key == "tdm").unwrap();
            let playlist = catalog.playlists.iter().find(|p| p.key == "tdm").unwrap();
            let maps: Vec<_> = catalog.maps.iter().filter(|m| m.modes.contains(&mode.key)).take(2).collect();
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, playlist.id, maps[0].id, mode.id, maps[1].id, catalog.random_vote_id]);
            let definition = playlists::defaults(build).into_iter().find(|p| p.key == "tdm").unwrap();
            let snapshot = Snapshot { playlist: definition, selected: None, state: Phase::Voting, duration_ms: 25_000,
                remaining_ms: 12_345, winner: None, candidates: vec![
                    Candidate { map_id: maps[0].id, mode_id: mode.id, item_index: 0, votes: 1 },
                    Candidate { map_id: maps[1].id, mode_id: mode.id, item_index: 1, votes: 0 },
                    Candidate { map_id: catalog.random_vote_id, mode_id: Id::NULL, item_index: -1, votes: 1 },
                ] };
            snapshot.validate(build).unwrap();
            let message = Message::parse(&snapshot.packet(build, &ids, Duration::from_millis(12_345))).unwrap();
            assert_eq!(message.opcode, build.events.map_ballot);
            assert_eq!(message.body, ballot);
            for (body, expected_map, expected_mode, expected_index) in [
                (normal, maps[0].id, mode.id, 0), (random, catalog.random_vote_id, Id::NULL, -1),
            ] {
                let decoded = vote(build, &body).unwrap();
                assert_eq!((decoded.map, decoded.mode, decoded.item_index), (expected_map, expected_mode, expected_index));
                assert!(vote(build, &body[..body.len()-1]).is_err());
                let mut trailing = body;
                trailing.push(0);
                assert!(vote(build, &trailing).is_err());
            }
            assert!(vote(build, &hex::decode("0000000000").unwrap()).is_err());
        }
        assert_eq!(season2().events.map_vote_winner, None, "Season 2 event 274 has a different payload");
        let mut w = Writer::default();
        w.int(2);
        let winner = Message::parse(&w.into_message(season3().events.map_vote_winner.unwrap())).unwrap();
        assert_eq!(winner.body, fixture!("season3-map-winner"));
    }
}
