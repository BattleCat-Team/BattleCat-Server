//! Native skill-start containers (S2 event 37, S3 event 40).
//! Parsing a request does not authorize its script or execute its graph.

use anyhow::ensure;

use crate::build::Season;
use crate::wire::{Id, IdTable, Reader, Writer};

mod frag;
pub use frag::Frag;
pub mod barrier;
pub mod equipped;
pub use equipped::EquippedSkill;

#[derive(Debug, PartialEq)]
pub struct Argument {
    pub type_name: String,
    pub text: String,
}

#[derive(Debug, PartialEq)]
pub struct StartRequest {
    pub actor: Id,
    /// Main script resource and its two optional related resources.
    pub scripts: [Id; 3],
    pub instance: Id,
    pub arguments: Vec<Argument>,
    pub flags: u8,
    pub reused_instance: bool,
}

impl StartRequest {
    /// Server starts use indexed IDs, announced before this frame.
    pub fn message(&self, ids: &IdTable, season: Season) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        for id in [self.actor, self.scripts[0], self.scripts[1], self.instance, self.scripts[2]] { w.id(id); }
        w.uint(self.arguments.len() as u32);
        for argument in &self.arguments {
            w.string(&argument.type_name);
            w.string(&argument.text);
        }
        w.byte(self.flags);
        w.boolean(self.reused_instance);
        w.empties(3);
        w.into_message(match season { Season::Season2 => 37, Season::Season3 => 40 })
    }

    /// Captured S3 client requests have empty graph-state collections. Nonempty state
    /// needs its own verified codec before the server can accept it.
    pub fn parse(body: &[u8], player: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let actor = r.raw_id()?;
        ensure!(actor == player, "skill request targets a different player");
        let primary = r.raw_id()?;
        let secondary = r.raw_id()?;
        let instance = r.raw_id()?;
        let tertiary = r.raw_id()?;
        ensure!(primary != Id::NULL, "skill request has no script");
        ensure!(instance != Id::NULL && instance != player && instance != primary, "invalid skill instance ID");
        let count = r.uint()?;
        ensure!(count <= 8, "too many skill arguments");
        let mut arguments = Vec::new();
        for _ in 0..count {
            arguments.push(Argument { type_name: r.string(128)?.to_owned(), text: r.string(4096)?.to_owned() });
        }
        let flags = r.byte()?;
        let reused_instance = r.boolean()?;
        ensure!(r.uint()? == 0, "skill graph bit state is not implemented");
        ensure!(r.uint()? == 0, "skill graph continuations are not implemented");
        ensure!(r.uint()? == 0, "skill graph value state is not implemented");
        r.finish()?;
        Ok(Self { actor, scripts: [primary, secondary, tertiary], instance, arguments, flags, reused_instance })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn captured_frag_start_matches_the_original_s3_container_codec() {
        let frame = Message::parse(&fixture!("season3-frag-skill-start")).unwrap();
        assert_eq!(frame.opcode, 40);
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let script = Id::from_guid("BCDE37F15FCA1CBF000EC09376FD3A7B").unwrap();
        let instance = Id::from_guid("C25310436AD3EF6500012C930D03DACC").unwrap();
        assert_eq!(request.scripts, [script, Id::NULL, Id::NULL]);
        assert_eq!(request.instance, instance);
        assert_eq!((request.flags, request.reused_instance), (1, false));
        assert_eq!(request.arguments.len(), 1);
        assert_eq!(request.arguments[0].type_name, "SkillScriptDeployInfoDataType");
        assert!(request.arguments[0].text.contains("ThrowId = 1, TimeLeftMS = 200308,"));

        // Original 1bf6f0 encoder output, with the typed-text boundary preserved.
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, script, instance]);
        assert_eq!(Message::parse(&request.message(&ids, Season::Season3)).unwrap().body, fixture!("season3-frag-skill-start-indexed"));
    }

    #[test]
    fn rejects_truncation_a_foreign_actor_and_unverified_graph_state() {
        let frame = Message::parse(&fixture!("season3-frag-skill-start")).unwrap();
        for end in 0..frame.body.len() {
            assert!(StartRequest::parse(&frame.body[..end], LOCAL_PLAYER).is_err(), "truncated at {end}");
        }
        let mut foreign = frame.body.clone();
        foreign[0] ^= 1;
        assert!(StartRequest::parse(&foreign, LOCAL_PLAYER).is_err());
        let mut graph_state = frame.body;
        *graph_state.last_mut().unwrap() = 1;
        assert!(StartRequest::parse(&graph_state, LOCAL_PLAYER).is_err());
    }
}
