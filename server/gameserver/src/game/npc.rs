//! Original NPC creation message shared by training targets and deployed devices.

use crate::{build::{Build, Codec}, content::Spawn, wire::{Id, IdTable, Writer}};

pub struct Npc {
    pub entity: Id,
    pub template: Id,
    pub spawn: Spawn,
    pub owner: Id,
    pub instance: Id,
}

impl Npc {
    pub fn create(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        for coordinate in self.spawn.position { w.float(coordinate); }
        w.float(self.spawn.angle);
        w.id(Id::NULL);
        w.empty(); w.int(0); w.id(Id::NULL); w.empty(); w.int(0);
        w.boolean(false);
        // These are agent state counters and attributes, not hit points.
        for _ in 0..build.layout.npc_state_counters { w.int(0); }
        w.empty();
        w.id(self.entity);
        w.uint(u32::try_from(self.entity.low).expect("server NPC handle"));
        w.int(-1);
        if build.codec == Codec::Season3 { w.uint(0); }
        w.boolean(true);
        w.int(2); // NPC role; the template supplies the archetype.
        for _ in 0..3 { w.int(0); }
        w.id(Id::NULL); w.float(0.); w.int(0);
        w.empties(9);
        w.int(-2); w.boolean(false);
        w.id(self.owner); w.uint(u32::MAX); w.boolean(false);
        w.id(Id::NULL); w.id(self.template);
        w.byte(0); w.int(58);
        w.id(Id::NULL); w.id(self.instance); w.id(Id::NULL);
        w.boolean(false); w.boolean(false); w.boolean(false);
        w.string("");
        w.into_message(build.events.create_npc)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    #[test]
    fn range_target_creation_matches_both_original_codecs_and_validators() {
        let npc = Npc {
            entity: Id { low: 0x10000, high: 0x100000000 },
            template: Id::from_guid("93D8B0CA618A38C50005FABB666876C5").unwrap(),
            spawn: Spawn { position: [-784.78674, 25.0017, 279.47513], angle: std::f32::consts::FRAC_PI_2 },
            owner: Id::NULL, instance: Id::NULL,
        };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, npc.entity, npc.template]);
        for (build, raw) in [(season2(), fixture!("season2-range-target-create-raw")),
                             (season3(), fixture!("season3-range-target-create-raw"))] {
            let event = Message::parse(&npc.create(build, &ids)).unwrap();
            assert_eq!(event.opcode, build.events.create_npc);
            assert_eq!(event.body, raw);
        }
    }
}
