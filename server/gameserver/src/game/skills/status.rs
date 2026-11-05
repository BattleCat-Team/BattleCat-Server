//! A status an ability keeps on its user: a dummy talent action plus its graph on every client
//! that shows the user. The server owns the status's lifetime.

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
        let mut frames = events::announce(build, ids, &[self.kind.status_script, graph]);
        frames.extend(super::start_for_rule(build, actor, self.kind.status_script, graph, self.rule, ids));
        self.graph = Some(graph);
        frames
    }

    pub fn end(self, build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
        let mut frames = events::talent_rule(build, actor, self.rule, self.kind.status_action, TalentRuleState::End, ids);
        if let Some(graph) = self.graph { frames.extend(super::stop(build, actor, graph, ids)); }
        frames
    }
}
