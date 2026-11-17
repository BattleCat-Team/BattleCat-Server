//! A timed native talent action on an agent, optionally accompanied by a graph.
//! The server owns its lifetime and replicates it to the agent's observers.

use crate::build::Build;
use crate::content::SelfStatus;
use crate::game::events::{self, TalentRuleState};
use crate::wire::{Id, IdTable};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UserStatus {
    pub kind: SelfStatus,
    pub rule: Id,
    /// The ability item and the delay after the status ends until it is ready again.
    pub item: Id,
    pub refill_ms: u64,
    /// Absent until the client has processed the rule, one tick after it.
    pub graph: Option<Id>,
    pub remaining_ms: u64,
    pub until: u64,
}

impl UserStatus {
    pub fn activate(self, build: &Build, actor: Id, ids: &mut IdTable) -> Vec<u8> {
        let mut frames = events::announce(build, ids, &[self.kind.status_action, self.rule]);
        frames.extend(events::talent_rule(build, actor, self.rule, self.kind.status_action,
            TalentRuleState::Activate { remaining_ms: self.remaining_ms }, ids));
        frames
    }

    pub fn start_graph(&mut self, build: &Build, actor: Id, graph: Id, ids: &mut IdTable) -> Vec<u8> {
        if self.graph.is_some() { return Vec::new(); }
        let Some(script) = self.kind.status_script else { return Vec::new(); };
        let mut frames = events::announce(build, ids, &[script, graph]);
        frames.extend(super::start_for_rule(build, actor, script, graph, self.rule, ids));
        self.graph = Some(graph);
        frames
    }

    pub fn end(self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let mut frames = events::talent_rule(build, actor, self.rule, self.kind.status_action, TalentRuleState::End, ids);
        if let Some(graph) = self.graph { frames.extend(super::stop(build, actor, graph, ids)); }
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::world::LOCAL_PLAYER;

    #[test]
    fn a_queued_and_replicated_start_share_one_graph_for_cleanup() {
        let build = crate::build::season3();
        let script = Id::from_guid("3AC9E53865F917560004E96ADD4DFB5A").unwrap();
        let kind = SelfStatus { status_action: Id::from_guid("3AC9E53865FA6A390004E90FDE451392").unwrap(),
            status_script: Some(script), blocks_fire: false, blocks_melee: false };
        let mut status = UserStatus { kind, rule: Id { low: 0x401, ..LOCAL_PLAYER }, item: Id::NULL,
            refill_ms: 0, graph: None, remaining_ms: 750, until: 1750 };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        status.activate(build, LOCAL_PLAYER, &mut ids);
        let graph = Id { low: 0x402, ..LOCAL_PLAYER };
        let duplicate = Id { low: 0x403, ..LOCAL_PLAYER };
        assert!(!status.start_graph(build, LOCAL_PLAYER, graph, &mut ids).is_empty());
        assert!(status.start_graph(build, LOCAL_PLAYER, duplicate, &mut ids).is_empty());
        assert_eq!(status.graph, Some(graph));
        assert!(ids.index(duplicate).is_none());
        let stop = super::super::stop(build, LOCAL_PLAYER, graph, &ids);
        assert!(status.end(build, LOCAL_PLAYER, &ids).ends_with(&stop));
    }
}
