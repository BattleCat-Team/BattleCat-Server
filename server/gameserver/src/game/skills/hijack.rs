//! Hijack's target validation: the equipment graph's `ValidateTargetEntitiesNode` sends its
//! candidates and waits for the server's answer in the same event (S3 event 390).
//!
//! Both directions run one native serializer (`1e7c860`): the node header, a packed byte, a counted
//! list of entity IDs, a counted list of line-of-sight positions and the camera position. The packed
//! byte holds the header's flag (bit 0, false) and the result (bit 1). The receiving node resolves the
//! listed entities in its own world as the validated array; the result selects its exit, the entities
//! when true and "none valid" when false.

use anyhow::ensure;

use crate::wire::{Id, IdTable, Reader, Writer};

/// Candidates one aim can name; the client's crosshair query is far smaller.
const MAX_TARGETS: u32 = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct Targets {
    pub actor: Id,
    pub instance: Id,
    pub node: i32,
    /// The candidates in the sender's world, each with the position its line of sight ended at.
    pub entities: Vec<(Id, [f32; 3])>,
    pub camera: [f32; 3],
}

impl Targets {
    /// A client request. The positions pair up with the entities.
    pub fn parse(body: &[u8], player: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        ensure!(r.int()? == 1, "unsupported validation actor count");
        let actor = r.raw_id()?;
        ensure!(actor == player, "validation targets a different player");
        let instance = r.raw_id()?;
        let node = r.int()?;
        ensure!(!r.boolean()? && !r.boolean()?, "unsupported validation flags");
        let count = r.uint()?;
        ensure!(count <= MAX_TARGETS, "too many validation candidates");
        let ids = (0..count).map(|_| r.raw_id()).collect::<anyhow::Result<Vec<_>>>()?;
        ensure!(r.uint()? == count, "validation candidates and positions differ");
        let entities = ids.into_iter().map(|id| Ok((id, r.finite_vec3()?))).collect::<anyhow::Result<Vec<_>>>()?;
        let camera = r.finite_vec3()?;
        r.finish()?;
        Ok(Self { actor, instance, node, entities, camera })
    }

    /// S2's report from its `WaitForSource` node. It carries no positions or camera; only S3's
    /// answer echoes them.
    pub fn reported(outputs: &super::NodeOutputs, player: Id) -> anyhow::Result<Self> {
        let ids = outputs.entities().ok_or_else(|| anyhow::anyhow!("Hijack candidates are not an entity array"))?;
        ensure!(ids.len() as u32 <= MAX_TARGETS, "too many Hijack candidates");
        Ok(Self { actor: player, instance: outputs.instance, node: outputs.node,
            entities: ids.into_iter().map(|id| (id, [0.; 3])).collect(), camera: [0.; 3] })
    }

    /// The answer: `valid` are the candidates the server accepts, as the sender's own entity IDs.
    /// IDs must be announced to the receiving client first.
    pub fn reply(&self, event: u16, valid: &[(Id, [f32; 3])], ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.int(1);
        w.id(self.actor);
        w.id(self.instance);
        w.int(self.node);
        w.boolean(false);
        w.boolean(!valid.is_empty());
        w.uint(valid.len() as u32);
        for &(entity, _) in valid { w.id(entity); }
        w.uint(valid.len() as u32);
        for &(_, position) in valid { for coordinate in position { w.float(coordinate); } }
        for coordinate in self.camera { w.float(coordinate); }
        w.into_message(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn a_season2_report_names_the_hijacked_entity() {
        let message = Message::parse(&fixture!("season2-hijack-outputs-barrier-input")).unwrap();
        assert_eq!(message.opcode, crate::build::season2().events.graph_outputs.unwrap());
        let outputs = crate::game::skills::NodeOutputs::parse(&message.body, LOCAL_PLAYER).unwrap();
        assert_eq!(Some(outputs.node), crate::build::season2().hijack_outputs_node);
        let targets = Targets::reported(&outputs, LOCAL_PLAYER).unwrap();
        assert_eq!(targets.entities, [(Id { low: 0x8000_0000, high: 0x1_0000_0000 }, [0.; 3])]);
    }

    #[test]
    fn captured_requests_parse_as_the_empty_and_one_target_cases() {
        let none = Message::parse(&fixture!("season3-hijack-targets-none-input")).unwrap();
        assert_eq!(none.opcode, 390);
        let none = Targets::parse(&none.body, LOCAL_PLAYER).unwrap();
        assert_eq!((none.node, none.entities.len()), (43563, 0));
        let barrier = Message::parse(&fixture!("season3-hijack-targets-barrier-input")).unwrap();
        let barrier = Targets::parse(&barrier.body, LOCAL_PLAYER).unwrap();
        assert_eq!(barrier.entities.len(), 1);
        assert_eq!(barrier.entities[0].0, Id { low: 0x8000_0001, high: 0x1_0000_0000 });
        let body = Message::parse(&fixture!("season3-hijack-targets-barrier-input")).unwrap().body;
        for end in 0..body.len() { assert!(Targets::parse(&body[..end], LOCAL_PLAYER).is_err()); }
    }

    #[test]
    fn a_reply_repeats_the_node_header_and_flags_the_result() {
        let frame = Message::parse(&fixture!("season3-hijack-targets-barrier-input")).unwrap();
        let request = Targets::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, request.instance, request.entities[0].0]);
        let event = 390;

        let accepted = Message::parse(&request.reply(event, &request.entities, &ids)).unwrap();
        let mut r = Reader::new(&accepted.body);
        assert_eq!(r.int().unwrap(), 1);
        assert_eq!(r.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
        assert_eq!(r.uint().unwrap(), ids.index(request.instance).unwrap());
        assert_eq!(r.int().unwrap(), 43563);
        assert!(!r.boolean().unwrap() && r.boolean().unwrap());
        assert_eq!(r.uint().unwrap(), 1);
        assert_eq!(r.uint().unwrap(), ids.index(request.entities[0].0).unwrap());
        assert_eq!(r.uint().unwrap(), 1);
        for coordinate in request.entities[0].1 { assert_eq!(r.f32().unwrap(), coordinate); }
        for coordinate in request.camera { assert_eq!(r.f32().unwrap(), coordinate); }
        r.finish().unwrap();
        assert_eq!(accepted.body, fixture!("season3-hijack-targets-reply"));

        let refused = Message::parse(&request.reply(event, &[], &ids)).unwrap();
        let mut r = Reader::new(&refused.body);
        r.int().unwrap(); r.uint().unwrap(); r.uint().unwrap(); r.int().unwrap();
        assert!(!r.boolean().unwrap() && !r.boolean().unwrap());
        assert_eq!((r.uint().unwrap(), r.uint().unwrap()), (0, 0));
        assert_eq!(r.finite_vec3().unwrap(), request.camera);
        r.finish().unwrap();
    }
}
