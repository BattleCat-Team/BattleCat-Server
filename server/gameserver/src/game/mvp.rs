//! The post-game MVP scene of `scr_bc_lt_mvp`: the MVP's presentation NPC, dressed by `bc_mvp_oufit`, plays the MVP
//! stage's cutscene through each client's cutscene component (event 115).

use crate::{build::{Build, MvpScene}, content::Spawn, wire::{Id, IdTable, Writer}};
use super::{events, npc::Npc, skills};

/// Cutscene commands (Xbox `142148ed0`, S3 `142e2c0`); other values set the cutscene's state. The component starts
/// every registered cutscene at state 0 and plays one only from states 1 and 2.
const AVAILABLE: u8 = 1;
const STOP: u8 = 3;
/// Queues the cutscene: the client plays the nearest sequence entity using it once its timeline is loaded.
const PLAY: u8 = 4;

/// The outfit script's instance under the NPC.
const OUTFIT_CHILD: u32 = 1;

/// Shows `npc` on the stage dressed as the MVP (`mvp`, as this client names them) and plays the scene with it.
pub fn show(build: &Build, scene: &MvpScene, stage: Spawn, female: bool, mvp: Id, npc: Id, ids: &mut IdTable) -> Vec<u8> {
    let template = if female { scene.female_npc } else { scene.male_npc };
    let instance = skills::nth_child(npc, OUTFIT_CHILD);
    let mut frames = events::announce(build, ids, &[npc, template, scene.outfit_script, instance, scene.fallback_outfit, scene.cutscene]);
    frames.extend(Npc { entity: npc, template, spawn: stage, owner: Id::NULL, instance: Id::NULL }.create(build, ids));
    frames.extend(skills::StartRequest { actor: npc, scripts: [scene.outfit_script, Id::NULL, Id::NULL], instance,
        arguments: vec![
            skills::Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", mvp.to_guid()) },
            skills::Argument { type_name: "RShared:ItemType".to_owned(), text: format!("#{}", scene.fallback_outfit.to_guid()) }],
        flags: 0, reused_instance: false }.message(ids, build));
    frames.extend(cutscene(build, ids, scene.cutscene, AVAILABLE, None));
    frames.extend(cutscene(build, ids, scene.cutscene, PLAY, Some(npc)));
    frames
}

/// Ends the scene and removes its NPC.
pub fn hide(build: &Build, scene: &MvpScene, npc: Id, ids: &IdTable) -> Vec<u8> {
    let mut frames = cutscene(build, ids, scene.cutscene, STOP, None);
    frames.extend(events::remove_entity(build, npc, ids));
    frames
}

fn cutscene(build: &Build, ids: &IdTable, cutscene: Id, command: u8, agent: Option<Id>) -> Vec<u8> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::season3, game::world::LOCAL_PLAYER, wire::{FrameReader, Message}};

    #[test]
    fn the_scene_makes_the_cutscene_available_before_playing_it_with_the_npc_bound() {
        let build = season3();
        let scene = build.mvp_scene.expect("S3 MVP scene");
        let npc = Id { low: 0x8000_0000, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let frames = show(build, &scene, Spawn { position: [0.; 3], angle: 0. }, false, LOCAL_PLAYER, npc, &mut ids);
        let mut reader = FrameReader::default();
        reader.push(&frames);
        let mut messages = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() { messages.push(Message::parse(&frame).unwrap()); }
        let index = |id: Id| ids.index(id).unwrap() as u8;
        let cutscenes: Vec<_> = messages.iter().filter(|m| Some(m.opcode) == build.events.cutscene_change).map(|m| m.body.clone()).collect();
        assert_eq!(cutscenes, [vec![index(scene.cutscene), AVAILABLE, 0], vec![index(scene.cutscene), PLAY, 1, 0, 1, index(npc)]]);
        let opcodes: Vec<_> = messages.iter().map(|m| m.opcode).collect();
        let created = opcodes.iter().position(|&op| op == build.events.create_npc).unwrap();
        let dressed = opcodes.iter().position(|&op| op == build.events.skill_start).unwrap();
        assert!(created < dressed, "the outfit script runs on the created NPC");
    }
}
