//! The post-game MVP scene: a soldier stand-in dressed as the MVP plays the MVP stage's cutscene through each client's
//! cutscene component (event 115). The original `scr_bc_lt_mvp` binds an NPC, but a client NPC cannot wear an outfit;
//! a soldier builds its character from the equipped outfit.

use crate::{build::Build, content::Spawn, wire::{Id, IdTable, Reader, Writer}};
use super::{events, npc::PLAYER_ROLE, player::Appearance, remote_player::{self, RemotePlayer}};

/// Cutscene commands (Xbox `142148ed0`, S3 `142e2c0`); other values set the cutscene's state. The component starts
/// every registered cutscene at state 0 and plays one only from states 1 and 2.
const AVAILABLE: u8 = 1;
const STOP: u8 = 3;
/// Queues the cutscene: the client plays the nearest sequence entity using it once its timeline is loaded.
const PLAY: u8 = 4;

/// Arena's stage point lies 4 mm inside the platform's collision; a soldier created there falls through to the floor
/// 3 m below, from where the cutscene would blend it in.
const STAGE_CLEARANCE: f32 = 0.05;

/// The stand-in's profile key; it must differ from every real player's so the client files it separately.
const STAND_IN_PROFILE: [u8; 16] = [0x4d, 0x56, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// Creates the MVP's stand-in on the stage, standing, ahead of the cutscene. A bound soldier's animation update
/// (S3 `210ea20`) reads the loaded weapon state of every weapon-type item it carries, and the client loads only the
/// drawn weapon's, so the stand-in keeps just its primary; any other weapon, ability or gadget crashes the client. The
/// overlay's name, score and player card come from the match result's MVP row, not from the stand-in.
pub fn stand_in(build: &Build, stage: Spawn, appearance: &Appearance, entity: Id, clock: u64, ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
    let [x, y, z] = stage.position;
    let spawn = Spawn { position: [x, y + STAGE_CLEARANCE, z], ..stage };
    let soldier = RemotePlayer { entity, role: PLAYER_ROLE, spawn, health: appearance.health, team: None, input_sequence: -1,
        profile: STAND_IN_PROFILE, name: "MVP".to_owned(), pose: Id::NULL, card: Id::NULL, score: 0 };
    let (mut frames, mut inventory) = remote_player::show(build, &soldier, appearance, ids, clock)?;
    frames.extend(inventory.keep_primary_only(build, entity, ids));
    frames.extend(remote_player::standing(build, entity, spawn, appearance.health, clock, ids)?);
    Ok(frames)
}

/// Plays the cutscene with the stand-in bound to its agent slot.
pub fn play(build: &Build, cutscene: Id, stand_in: Id, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = events::announce(build, ids, &[cutscene]);
    frames.extend(change(build, ids, cutscene, AVAILABLE, None));
    frames.extend(change(build, ids, cutscene, PLAY, Some(stand_in)));
    frames
}

/// Ends the scene and removes its stand-in.
pub fn hide(build: &Build, cutscene: Id, stand_in: Id, ids: &IdTable) -> Vec<u8> {
    let mut frames = change(build, ids, cutscene, STOP, None);
    frames.extend(events::remove_entity(build, stand_in, ids));
    frames
}

fn change(build: &Build, ids: &IdTable, cutscene: Id, command: u8, agent: Option<Id>) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(cutscene);
    w.byte(command);
    w.boolean(agent.is_some());
    if let Some(agent) = agent {
        // RShared_SequenceBindings (Xbox `14189ac90`): external props in order, then agents; the first agent fills
        // the sequence's first `Agent:AgentSlot`.
        w.uint(0);
        w.uint(1);
        w.id(agent);
    }
    w.into_message(build.events.cutscene_change.expect("a build with an MVP scene"))
}

/// The target and sender are match agents, followed by the chosen emoji resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Emoji {
    pub target: Id,
    pub sender: Id,
    pub item: Id,
}

impl Emoji {
    pub fn read(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let emoji = Self { target: r.raw_id()?, sender: r.raw_id()?, item: r.raw_id()? };
        r.finish()?;
        Ok(emoji)
    }

}

/// HighFiveUpdate replaces the client map from player agents to received emoji lists.
pub fn emoji_update(build: &Build, votes: &[(Id, Vec<Id>)], ids: &mut IdTable) -> Vec<u8> {
    let fields: Vec<_> = votes.iter().flat_map(|(target, emojis)| std::iter::once(*target).chain(emojis.iter().copied())).collect();
    let mut frames = events::announce(build, ids, &fields);
    let mut w = Writer::with_ids(ids);
    w.uint(votes.len() as u32);
    for (target, emojis) in votes {
        w.id(*target);
        w.uint(emojis.len() as u32);
        for &emoji in emojis { w.id(emoji); }
    }
    frames.extend(w.into_message(build.events.mvp_emoji_update));
    frames
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::{FrameReader, Message}};

    fn messages(frames: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::default();
        reader.push(frames);
        let mut messages = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() { messages.push(Message::parse(&frame).unwrap()); }
        messages
    }

    #[test]
    fn captured_vote_becomes_a_tally_for_the_receiving_view() {
        let vote = Message::parse(&fixture!("season3-mvp-emoji-vote")).unwrap();
        assert_eq!(vote.opcode, season3().events.mvp_emoji_vote);
        let vote = Emoji::read(&vote.body).unwrap();
        assert_eq!(vote.sender, LOCAL_PLAYER);
        assert_eq!(vote.target, Id { low: 0x30001, ..LOCAL_PLAYER });
        assert_eq!(vote.item, Id::from_guid("77CAF215622AA1200002FACC4954B1CE").unwrap());

        for build in [season2(), season3()] {
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let tally = [(LOCAL_PLAYER, vec![vote.item, vote.item])];
            let updates = messages(&emoji_update(build, &tally, &mut ids));
            let update = updates.last().unwrap();
            assert_eq!(update.opcode, build.events.mvp_emoji_update);
            let mut reader = Reader::new(&update.body);
            assert_eq!(reader.uint().unwrap(), 1);
            assert_eq!(reader.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
            assert_eq!(reader.uint().unwrap(), 2);
            for _ in 0..2 {
                assert_eq!(reader.uint().unwrap(), ids.index(vote.item).unwrap());
            }
            reader.finish().unwrap();
        }
    }

    #[test]
    fn the_stand_in_stands_with_only_its_primary() {
        let build = season3();
        let entity = Id { low: 0x8000_0000, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let appearance = remote_player::bot_appearance().unwrap();
        let messages = messages(&stand_in(build, Spawn { position: [0.; 3], angle: 0. }, &appearance, entity, 0, &mut ids).unwrap());
        let opcodes: Vec<_> = messages.iter().map(|m| m.opcode).collect();
        assert_eq!(opcodes[..].iter().filter(|&&op| Some(op) == build.events.create_player).count(), 1);
        // Secondary, ability and ultimate leave; the bot loadout's secondary carries no attachments and it has no gadget.
        let destroyed = opcodes.iter().filter(|&&op| op == build.events.inventory_destroy).count();
        assert!(destroyed >= 3, "only {destroyed} items removed");
        assert_eq!(opcodes.last().copied(), build.events.relayed_input, "the standing record comes last");
    }

    #[test]
    fn the_mvp_animation_picks_its_cutscene_and_unknown_poses_fall_back_to_bottleshoot() {
        let scene = season3().mvp_scene.as_ref().expect("S3 MVP scene");
        let juggling = Id::from_guid("DD301E9561803F620002E0F0063846FF").unwrap();
        assert_eq!(scene.cutscene(juggling, false), Id::from_guid("E6BA522D615326D1000483A8C09E68FB").unwrap());
        assert_eq!(scene.cutscene(juggling, true), Id::from_guid("863F2993636AEF630007891DDC2D75D6").unwrap());
        assert_eq!(scene.cutscene(Id::NULL, true), scene.female_cutscene);
    }

    #[test]
    fn the_cutscene_is_made_available_and_played_with_the_stand_in() {
        for build in [season2(), season3()] {
            let scene = build.mvp_scene.as_ref().expect("MVP scene");
            let stand_in = Id { low: 0x8000_0000, ..LOCAL_PLAYER };
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER, stand_in]);
            let cutscene = scene.cutscene(Id::NULL, false);
            let messages = messages(&play(build, cutscene, stand_in, &mut ids));
            let index = |id: Id| ids.index(id).unwrap() as u8;
            let cutscenes: Vec<_> = messages.iter().filter(|m| Some(m.opcode) == build.events.cutscene_change).map(|m| m.body.clone()).collect();
            assert_eq!(cutscenes, [vec![index(cutscene), AVAILABLE, 0], vec![index(cutscene), PLAY, 1, 0, 1, index(stand_in)]]);
        }
    }
}
