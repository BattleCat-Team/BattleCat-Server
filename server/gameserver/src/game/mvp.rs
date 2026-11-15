//! The post-game MVP scene of `scr_bc_lt_mvp`: the MVP's presentation NPC, dressed by `bc_mvp_oufit`, plays the MVP
//! stage's cutscene through each client's cutscene component (event 115).

use crate::{build::{Build, MvpScene}, content::Spawn, wire::{Id, IdTable, Writer}};
use super::{events, npc::Npc, player::Appearance, remote_player::{self, RemotePlayer}, skills, world::LOCAL_PLAYER};

/// Cutscene commands (Xbox `142148ed0`, S3 `142e2c0`); other values set the cutscene's state. The component starts
/// every registered cutscene at state 0 and plays one only from states 1 and 2.
const AVAILABLE: u8 = 1;
const STOP: u8 = 3;
/// Queues the cutscene: the client plays the nearest sequence entity using it once its timeline is loaded.
const PLAY: u8 = 4;

/// The outfit and visibility scripts' instances under the NPC.
const OUTFIT_CHILD: u32 = 1;
const VISIBILITY_CHILD: u32 = 2;

/// Arena's stage point lies 4 mm inside the platform's collision; a soldier created there falls through to the floor
/// 3 m below and plays the cutscene out of the camera's view.
const STAGE_CLEARANCE: f32 = 0.05;

/// The stand-in's profile key; it must differ from every real player's so the client files it separately.
const STAND_IN_PROFILE: [u8; 16] = [0x4d, 0x56, 0x50, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// Shows a soldier stand-in dressed as the MVP on the stage and plays the cutscene with it. The MVP NPC templates
/// cannot carry an outfit: a client NPC takes its gear only from its template's visual generation, which for
/// `bc_mvp_npc` is a bare skeleton, while soldiers rebuild their character from the equipped outfit.
pub fn show(build: &Build, scene: &MvpScene, stage: Spawn, female: bool, appearance: &Appearance, stand_in: Id, clock: u64,
    ids: &mut IdTable) -> anyhow::Result<Vec<u8>> {
    let cutscene = cutscene_for(scene, female);
    let mut frames = events::announce(build, ids, &[cutscene]);
    let [x, y, z] = stage.position;
    let spawn = Spawn { position: [x, y + STAGE_CLEARANCE, z], ..stage };
    let soldier = RemotePlayer { entity: stand_in, role: super::npc::PLAYER_ROLE, spawn, health: appearance.health, team: None, input_sequence: -1,
        profile: STAND_IN_PROFILE, name: "MVP".to_owned(), pose: Id::NULL, card: Id::NULL, score: 0 };
    // The sequence brings its own revolver; the original presentation NPC carries no weapon.
    frames.extend(remote_player::show(build, &soldier, appearance, false, ids, clock)?.0);
    frames.extend(change(build, ids, cutscene, AVAILABLE, None));
    frames.extend(change(build, ids, cutscene, PLAY, Some(stand_in)));
    Ok(frames)
}

/// Moves the viewer's own player onto the stage and plays the cutscene with it: unlike a remote soldier, the local
/// player has the agent state the cinematic controller drives.
pub fn show_local(build: &Build, scene: &MvpScene, stage: Spawn, female: bool, ids: &mut IdTable) -> Vec<u8> {
    let cutscene = cutscene_for(scene, female);
    let mut frames = events::announce(build, ids, &[cutscene]);
    let [x, y, z] = stage.position;
    let spawn = Spawn { position: [x, y + STAGE_CLEARANCE, z], ..stage };
    frames.extend(events::ExitAfterlife::spawn(LOCAL_PLAYER, spawn).message(build, ids));
    frames.extend(change(build, ids, cutscene, AVAILABLE, None));
    frames.extend(change(build, ids, cutscene, PLAY, Some(LOCAL_PLAYER)));
    frames
}

/// Which of the presentation NPC's scripts run; the admin preview leaves some out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Steps {
    pub outfit: bool,
    pub visible: bool,
    /// Runs the visibility script with `false` instead.
    pub hide: bool,
    /// Equips the fallback outfit as an inventory item.
    pub item_outfit: bool,
    /// Rebuilds the appearance after the outfit item.
    pub appearance: bool,
    /// Gives the NPC the player faction.
    pub faction: bool,
    /// Dresses the NPC like a bot soldier: faction, character, outfit, loadout, appearance.
    pub soldier: bool,
    /// Sends only the outfit FactionUpdate (kind 7) with the fallback outfit.
    pub outfit_update: bool,
    /// Sends only the character FactionUpdate (kind 4) with the bot character.
    pub character_update: bool,
}

/// The presentation NPC at `spawn`, dressed and made visible as `steps` say.
pub fn presenter(build: &Build, scene: &MvpScene, spawn: Spawn, female: bool, mvp: Id, npc: Id, steps: Steps, clock: i64,
    ids: &mut IdTable) -> Vec<u8> {
    let template = if female { scene.female_npc } else { scene.male_npc };
    let instance = skills::nth_child(npc, OUTFIT_CHILD);
    let visibility = skills::nth_child(npc, VISIBILITY_CHILD);
    let mut frames = events::announce(build, ids,
        &[npc, template, scene.outfit_script, instance, scene.fallback_outfit, scene.visibility_script, visibility]);
    frames.extend(Npc { entity: npc, template, spawn, owner: Id::NULL, instance: Id::NULL }.create(build, ids));
    if steps.faction {
        frames.extend(events::announce(build, ids, &[build.player_profile]));
        frames.extend(events::faction_snapshot(build, npc, build.player_profile, ids));
    }
    frames.extend(scripts(build, scene, mvp, npc, steps, ids));
    // A created NPC stays unrendered until its first health snapshot.
    frames.extend(events::health_snapshot(build, npc, clock, 100, ids));
    frames
}

/// Runs the outfit and visibility scripts on an existing presentation NPC as `steps` say.
pub fn scripts(build: &Build, scene: &MvpScene, mvp: Id, npc: Id, steps: Steps, ids: &mut IdTable) -> Vec<u8> {
    let instance = skills::nth_child(npc, OUTFIT_CHILD);
    let visibility = skills::nth_child(npc, VISIBILITY_CHILD);
    let mut frames = Vec::new();
    if steps.outfit { frames.extend(skills::StartRequest { actor: npc, scripts: [scene.outfit_script, Id::NULL, Id::NULL], instance,
        arguments: vec![
            skills::Argument { type_name: "RShared:Agent".to_owned(), text: format!("#&{}", mvp.to_guid()) },
            skills::Argument { type_name: "RShared:ItemType".to_owned(), text: format!("#{}", scene.fallback_outfit.to_guid()) }],
        flags: 0, reused_instance: false }.message(ids, build)); }
    if steps.item_outfit {
        frames.extend(super::inventory::Inventory::for_agent(npc).grant_outfit(build, npc, scene.fallback_outfit, ids));
    }
    if steps.appearance {
        frames.extend(events::appearance_snapshot(build, npc, ids));
    }
    if steps.soldier {
        let appearance = super::remote_player::bot_appearance().expect("bot appearance");
        let mut inventory = super::inventory::Inventory::for_agent(npc);
        frames.extend(super::remote_player::dress(build, npc, &mut inventory, None, &appearance, true, ids).expect("bot dress"));
    }
    if steps.outfit_update || steps.character_update {
        let appearance = super::remote_player::bot_appearance().expect("bot appearance");
        let mut inventory = super::inventory::Inventory::for_agent(npc);
        let character = appearance.character.expect("bot character");
        frames.extend(events::announce(build, ids, &[character, scene.fallback_outfit]));
        if steps.character_update {
            let update = super::actions::FactionUpdate { character, ..super::actions::FactionUpdate::new(super::actions::FactionUpdate::CHARACTER, appearance.faction) };
            frames.extend(update.message(build, npc, inventory.sequence(), ids));
        }
        if steps.outfit_update {
            let update = super::actions::FactionUpdate { outfit: scene.fallback_outfit,
                ..super::actions::FactionUpdate::new(super::actions::FactionUpdate::OUTFIT, appearance.faction) };
            frames.extend(update.message(build, npc, inventory.sequence(), ids));
        }
    }
    if steps.visible || steps.hide {
        frames.extend(skills::StartRequest { actor: npc, scripts: [scene.visibility_script, Id::NULL, Id::NULL], instance: visibility,
            arguments: vec![skills::Argument { type_name: "bool".to_owned(), text: (!steps.hide).to_string() }],
            flags: 0, reused_instance: false }.message(ids, build));
    }
    frames
}

pub fn cutscene_for(scene: &MvpScene, female: bool) -> Id {
    if female { scene.female_cutscene } else { scene.male_cutscene }
}

/// Ends the scene and removes its stand-in.
pub fn hide(build: &Build, cutscene: Id, npc: Id, ids: &IdTable) -> Vec<u8> {
    let mut frames = change(build, ids, cutscene, STOP, None);
    if npc != LOCAL_PLAYER { frames.extend(events::remove_entity(build, npc, ids)); }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::season3, game::world::LOCAL_PLAYER, wire::{FrameReader, Message}};

    #[test]
    fn the_scene_shows_a_soldier_stand_in_before_playing_the_cutscene_with_it() {
        let build = season3();
        let scene = build.mvp_scene.expect("S3 MVP scene");
        let stand_in = Id { low: 0x8000_0000, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let appearance = remote_player::bot_appearance().unwrap();
        let frames = show(build, &scene, Spawn { position: [0.; 3], angle: 0. }, false, &appearance, stand_in, 0, &mut ids).unwrap();
        let mut reader = FrameReader::default();
        reader.push(&frames);
        let mut messages = Vec::new();
        while let Some(frame) = reader.next_frame().unwrap() { messages.push(Message::parse(&frame).unwrap()); }
        let index = |id: Id| ids.index(id).unwrap() as u8;
        let cutscenes: Vec<_> = messages.iter().filter(|m| Some(m.opcode) == build.events.cutscene_change).map(|m| m.body.clone()).collect();
        let cutscene = scene.male_cutscene;
        assert_eq!(cutscenes, [vec![index(cutscene), AVAILABLE, 0], vec![index(cutscene), PLAY, 1, 0, 1, index(stand_in)]]);
        let opcodes: Vec<_> = messages.iter().map(|m| m.opcode).collect();
        let created = opcodes.iter().position(|&op| Some(op) == build.events.create_player).unwrap();
        let played = opcodes.iter().position(|&op| Some(op) == build.events.cutscene_change).unwrap();
        assert!(created < played, "the stand-in exists before the cutscene binds it");
    }
}
