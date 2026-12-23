//! Persistent object state: graph inputs of existing map props and server-created skill objects.
//! The event starts with a state group and a field mask that selects its collections.

use crate::build::Build;
use crate::content::SkillObject;
use crate::wire::{Id, IdTable, Writer};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldSkillObject {
    pub object: Id,
    pub owner: Id,
    pub source: Id,
    pub kind: crate::content::PredictedObject,
    pub position: [f32; 3],
    pub rotation: [f32; 3],
}

impl WorldSkillObject {
    pub fn message(self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.uint(0); w.uint(0x2000); w.uint(1);
        w.id(self.object);
        // Definition, parameters and world transform, and the health of an object that has one.
        w.byte(if self.kind.health.is_some() { 15 } else { 7 });
        w.uint(self.kind.type_id); w.id(self.owner); w.id(self.source); w.int(self.kind.spawn_node);
        w.empties(4);
        w.boolean(false);
        for value in self.position.into_iter().chain(self.rotation) { w.float(value); }
        if let Some(health) = self.kind.health { w.float(f32::from(health)); }
        w.boolean(false);
        w.into_message(build.events.object_state)
    }
}

/// Prop records (mask 4): type name, JSON value and pin ID. Retained for props still loading.
/// Fragment state and optional owner keep their native defaults.
pub fn prop_inputs(build: &Build, props: &[Id], inputs: &[(i32, bool)], ids: &IdTable) -> Vec<u8> {
    if props.is_empty() { return Vec::new(); }
    let mut w = Writer::with_ids(ids);
    write_prop_inputs(&mut w, props, inputs);
    w.into_message(build.events.object_state)
}

/// Configures spawn barrier props (`vfx_gamemode_spawn_barrier_plane_1m`): whether they are up (`pin 101`) and `PvPGameModeTeamRole` (`pin 102`: `"Attacker"` or `"Defender"`),
/// matching `scr_bc_spawnarea`'s `ScriptPropModifierDynamic`.
pub fn spawn_barriers(build: &Build, barriers: &[(Id, &str)], up: bool, ids: &IdTable) -> Vec<u8> {
    if barriers.is_empty() { return Vec::new(); }
    let mut w = Writer::with_ids(ids);
    w.uint(0); // Persistent state group.
    w.uint(4); // Prop-state collection only.
    w.uint(u32::try_from(barriers.len()).expect("barrier count"));
    for &(prop, role) in barriers {
        w.id(prop);
        w.empty(); // Fragment state.
        w.uint(2);
        w.string("bool");
        w.string(if up { "true" } else { "false" });
        w.int(101);
        w.string("PvPGameModeTeamRole");
        w.string(&format!("\"{role}\""));
        w.int(102);
        w.id(Id::NULL); // Optional owner.
        w.boolean(true);
        w.boolean(false);
        w.boolean(true);
    }
    w.boolean(false); // Outer event flag.
    w.into_message(build.events.object_state)
}

fn write_prop_inputs(w: &mut Writer<'_>, props: &[Id], inputs: &[(i32, bool)]) {
    w.uint(0); // Persistent state group, not an input-action sequence.
    w.uint(4); // Prop-state collection only.
    w.uint(u32::try_from(props.len()).expect("prop count"));
    for &prop in props {
        w.id(prop);
        w.empty(); // Fragment state.
        w.uint(u32::try_from(inputs.len()).expect("input count"));
        for &(pin, value) in inputs {
            w.string("bool");
            w.string(if value { "true" } else { "false" });
            w.int(pin);
        }
        w.id(Id::NULL); // Optional owner.
        // Original 1c62c10 defaults; booleans share a byte across all prop records.
        w.boolean(true);
        w.boolean(false);
        w.boolean(true);
    }
    w.boolean(false); // Outer event flag.
}

/// One skill-object record (mask 0x2000) that follows its owner. The client's
/// RequestSpawnSkillObject node finds the object by the instance and node that spawned it.
pub fn attached_skill_object(build: &Build, object: Id, kind: &SkillObject, owner: Id, source: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.uint(0); // State group.
    w.uint(0x2000);
    w.uint(1);
    w.id(object);
    // Definition, parameters, transform and health; the client creates an object only with the
    // first three and takes its health from the record even without the health flag.
    w.byte(15);
    w.uint(kind.type_id);
    w.id(owner);
    w.id(source);
    w.int(kind.spawn_node);
    w.empties(4); // Two parameter collections of two lists each.
    w.boolean(true); // Bound to an entity rather than placed in the world.
    for _ in 0..3 { w.float(0.); } // Offset.
    w.int(-1); // No bone.
    w.id(owner);
    w.float(f32::from(kind.health));
    w.boolean(false); // Outer event flag.
    w.into_message(build.events.object_state)
}

/// A skill object's new health (record flag 8 alone). The client's `SkillScriptObjectOnDamageListenerNode`
/// reports the change; at zero it takes the object's death branch.
pub fn skill_object_health(build: &Build, object: Id, health: f32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.uint(0); // State group of the creation.
    w.uint(0x2000);
    w.uint(1);
    w.id(object);
    w.byte(8);
    w.float(health);
    w.boolean(false); // Outer event flag.
    w.into_message(build.events.object_state)
}

/// Destroys a skill object created in the same state group; removeEntity does not reach it.
pub fn remove_skill_object(build: &Build, object: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.uint(0); // State group of the creation.
    w.uint(0x2000);
    w.uint(1);
    w.id(object);
    w.boolean(false); // Outer event flag.
    w.into_message(build.events.object_removal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::content::items;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn world_grenade_objects_use_server_position_and_native_world_binding() {
        let object = WorldSkillObject { object: Id { low: 0x330, ..LOCAL_PLAYER }, owner: LOCAL_PLAYER,
            source: Id { low: 0x331, ..LOCAL_PLAYER }, kind: items::grenade().ground_object,
            position: [1., 2., 3.], rotation: [0.; 3] };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, object.object, object.source]);
        for build in [season2(), season3()] {
            let message = Message::parse(&object.message(build, &ids)).unwrap();
            assert_eq!(message.body, fixture!("grenade-ground-object-raw"));
        }
    }

    #[test]
    fn target_updates_match_original_encoder_and_decoder_fixtures() {
        let targets = &season2().practice.range_targets;
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        ids.add(targets);
        for (props, fixture) in [(&targets[..1], fixture!("season2-practice-target-state")),
                                 (targets, fixture!("season2-practice-targets-state"))] {
            let frame = prop_inputs(season2(), props, &[(102, true), (103, true), (104, true)], &ids);
            let message = Message::parse(&frame).unwrap();
            assert_eq!(message.opcode, 40);
            assert_eq!(message.body, fixture);
        }
        assert!(prop_inputs(season2(), &[], &[(102, true)], &ids).is_empty());
        let mut raw = Writer::default();
        write_prop_inputs(&mut raw, &season3().practice.range_targets[..1], &[(102, true), (103, true), (104, true)]);
        assert_eq!(raw.into_bytes(), fixture!("season3-practice-target-state-raw"));
    }

    #[test]
    fn silhouette_preview_matches_both_original_codecs() {
        let prop = Id::from_guid("749E5B7CE72100274CC2B4481C57A93E").unwrap();
        for raw in [fixture!("season2-silhouette-prop-state-raw"), fixture!("season3-silhouette-prop-state-raw")] {
            let mut w = Writer::default();
            write_prop_inputs(&mut w, &[prop], &[(107, true)]);
            assert_eq!(w.into_bytes(), raw);
        }
    }

    #[test]
    fn aegis_dome_matches_both_original_encoders_and_decoders() {
        let object = Id { low: 0x330, high: LOCAL_PLAYER.high };
        let source = Id { low: 0x331, high: LOCAL_PLAYER.high };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, object, source]);
        let dome = items::equipped_timed().object.unwrap();
        for (build, opcode) in [(season2(), 40), (season3(), 43)] {
            let message = Message::parse(&attached_skill_object(build, object, &dome, LOCAL_PLAYER, source, &ids)).unwrap();
            assert_eq!(message.opcode, opcode);
            assert_eq!(message.body, fixture!("aegis-dome-create"));
        }
    }

    #[test]
    fn aegis_dome_removal_matches_the_original_codecs() {
        let object = Id { low: 0x330, high: LOCAL_PLAYER.high };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, object]);
        for (build, opcode) in [(season2(), 398), (season3(), 401)] {
            let message = Message::parse(&remove_skill_object(build, object, &ids)).unwrap();
            assert_eq!(message.opcode, opcode);
            assert_eq!(message.body, fixture!("aegis-dome-remove"));
        }
    }
}
