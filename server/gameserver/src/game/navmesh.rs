//! NavMesh MultiState synchronization, separate from the visual world layers.

use crate::build::Build;
use crate::wire::Writer;

/// Enable the Practice navigation tiles before entering the world. The native manager
/// excludes state-dependent tiles until it receives their numeric state ID and stage.
pub fn practice(build: &Build) -> Vec<u8> {
    sync(build, &build.practice.navmesh_states)
}

pub(super) fn sync(build: &Build, states: &[crate::build::NavMeshState]) -> Vec<u8> {
    if states.is_empty() {
        return Vec::new();
    }
    let mut w = Writer::default();
    w.uint(u32::try_from(states.len()).expect("NavMesh state count"));
    for state in states {
        w.u64(state.id); // Numeric MultiState ID, not a session ID-table reference.
        w.u16(state.stage);
    }
    w.into_message(build.events.navmesh_sync)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::wire::Message;

    #[test]
    fn practice_state_matches_the_original_season2_encoder_and_decoder() {
        // Event 332 / 1a793b0 -> 1922770: count, u64 state ID, unsigned u16 stage.
        // Handler 2add800 -> 2dc9670 activates the NavMesh manager's state table.
        let event = Message::parse(&practice(season2())).unwrap();
        assert_eq!(event.opcode, 332);
        assert_eq!(event.body, fixture!("season2-practice-navmesh"));
    }

    #[test]
    fn season3_uses_its_original_practice_stage() {
        let event = Message::parse(&practice(season3())).unwrap();
        assert_eq!(event.opcode, 335);
        assert_eq!(event.body, [1, 1, 16]);
    }
}
