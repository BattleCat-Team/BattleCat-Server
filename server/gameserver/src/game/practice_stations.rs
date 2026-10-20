//! Original Practice station props, initialized once when the session starts.
//! Visibility and deployment are implemented; scoring, target damage and reset are pending.

use crate::build::Build;
use crate::wire::IdTable;

use super::{events, props};

pub fn initialize(build: &Build, ids: &mut IdTable) -> Vec<u8> {
    let targets = &build.practice.range_targets;
    if build.events.prop_state.is_none() || targets.is_empty() {
        return Vec::new();
    }
    // WH_ShootingRange_Target_Idle_Floor: Deployed, BaseVisible, Visible.
    let mut frames = events::announce(build, ids, targets);
    frames.extend(props::bool_inputs(build, targets, &[(102, true), (103, true), (104, true)], ids));
    frames
}
