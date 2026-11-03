//! Original NPC creation message shared by training targets and deployed devices, and the
//! creation base it shares with other players' agents.

use anyhow::Context;

use crate::{build::{Build, Codec}, content::Spawn, wire::{Id, IdTable, Writer}};

/// Dynamic NPC handles in one recipient's world, clear of local equipment, range targets,
/// soldiers and admin stand-ins. Unlike item/graph IDs these must fit in 32 bits.
pub struct Handles {
    available: std::ops::RangeInclusive<u32>,
}

impl Default for Handles {
    fn default() -> Self { Self { available: 0x8000_0000..=u32::MAX } }
}

impl Handles {
    pub fn allocate(&mut self) -> anyhow::Result<Id> {
        let handle = self.available.next().context("NPC network handles exhausted")?;
        Ok(Id { low: u64::from(handle), ..super::world::LOCAL_PLAYER })
    }
}

pub struct Npc {
    pub entity: Id,
    pub template: Id,
    pub spawn: Spawn,
    pub owner: Id,
    pub instance: Id,
}

/// The agent kind at creation base +752 (S3 109b150): 1 builds a full soldier, 2 looks up an NPC
/// template; 4 builds a lighter agent that crashes a gameplay world.
pub const PLAYER_ROLE: i32 = 1;
const NPC_ROLE: i32 = 2;

impl Npc {
    pub fn create(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        write_base(&mut w, build, self.spawn, self.entity, NPC_ROLE, None, None, -1);
        w.id(self.owner); w.uint(u32::MAX); w.boolean(false);
        w.id(Id::NULL); w.id(self.template);
        w.byte(0); w.int(58);
        w.id(Id::NULL); w.id(self.instance); w.id(Id::NULL);
        w.boolean(false); w.boolean(false); w.boolean(false);
        w.string("");
        w.into_message(build.events.create_npc)
    }
}

/// The creation base that NPC and player creation share (S3 232b370).
/// `input_sequence` (+888) seeds a remote soldier's input playback (S3 fdfde0): it plays relayed
/// records that build on it, or a stream starting at sequence 0. -1 waits for that start.
/// A player's `name` fills both name texts (S3 109b150): +32 becomes the agent's name (+1440, the
/// match roster's), +312 its player name (+1120), which the player profile of another player's
/// soldier shows in the kill feed, death screen and team bars. Line -1 marks literal text.
pub fn write_base(w: &mut Writer, build: &Build, spawn: Spawn, entity: Id, role: i32, name: Option<&str>,
    initial_health: Option<i32>, input_sequence: i32) {
    for coordinate in spawn.position { w.float(coordinate); }
    w.float(spawn.angle);
    let (text_id, text, line) = name.map_or((Id::NULL, "", 0), |name| (super::match_roster::LITERAL_NAME, name, -1));
    for _ in 0..2 {
        w.id(text_id);
        w.string(text);
        w.int(line);
    }
    w.boolean(false);
    // These are agent state counters and attributes, not hit points.
    for _ in 0..build.layout.npc_state_counters { w.int(0); }
    w.empty();
    w.id(entity);
    w.uint(u32::try_from(entity.low).expect("server agent handle"));
    w.int(input_sequence);
    if build.codec == Codec::Season3 { w.uint(0); }
    w.boolean(true);
    w.int(role);
    for _ in 0..3 { w.int(0); }
    w.id(Id::NULL); w.float(0.); w.int(0);
    w.empties(8);
    match initial_health {
        Some(health) => {
            w.u64(0x10); // Initial agent snapshot: health, before the agent's first update.
            w.i64(0);
            w.int(health);
            w.int(0);
        }
        None => w.u64(0), // NPC templates provide their initial resources.
    }
    w.int(-2); w.boolean(false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    #[test]
    fn a_remote_wall_keeps_its_network_handle_32_bit_and_its_graph_id_64_bit() {
        let actor = Id { low: 0x30001, ..LOCAL_PLAYER };
        let mut handles = Handles::default();
        let entity = handles.allocate().unwrap();
        let instance = crate::game::inventory::Inventory::for_agent(actor).instance();
        assert!(entity.low <= u64::from(u32::MAX));
        assert!(instance.low > u64::from(u32::MAX));
        let npc = Npc { entity, instance, owner: actor, template: crate::content::items::deployed_npc().npc_template,
            spawn: Spawn { position: [1., 2., 3.], angle: 0.25 } };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, actor, entity, instance, npc.template]);
        for (build, expected) in [(season2(), fixture!("season2-remote-barrier-create-raw")),
            (season3(), fixture!("season3-remote-barrier-create-raw"))] {
            let message = Message::parse(&npc.create(build, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.create_npc);
            assert_eq!(message.body, expected);
        }
    }

    #[test]
    fn exhausted_network_handles_fail_without_wrapping_into_another_namespace() {
        let mut handles = Handles { available: u32::MAX..=u32::MAX };
        assert_eq!(handles.allocate().unwrap().low, u64::from(u32::MAX));
        assert!(handles.allocate().is_err());
    }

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
