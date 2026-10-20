//! World mutex layers, switched with the native ForceSyncMutexLayers generic command.

use crate::build::Build;
use crate::wire::{Id, IdTable, Writer};

/// Enables the build's Practice layers; empty while they are unverified for the build.
pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    if build.practice.mutex_layers.is_empty() {
        return Vec::new();
    }
    force_sync(build, build.practice.mutex_layers, ids)
}

/// The argument lists indices in the world manager's layer-name table, not the map's
/// MultiStateStage numbers.
fn force_sync(build: &Build, layers: &[u16], ids: &IdTable) -> Vec<u8> {
    let argument = layers.iter().map(u16::to_string).collect::<Vec<_>>().join(" ");
    let mut w = Writer::with_ids(ids);
    w.empty();
    w.string("ForceSyncMutexLayers");
    w.int(0);
    w.string(&argument);
    w.id(Id::NULL);
    w.empty();
    w.into_message(build.events.generic_command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{SEASON_2, SEASON_3};
    use crate::wire::Message;

    #[test]
    fn season3_uses_its_own_layer_name_indices() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        let event = Message::parse(&practice(&SEASON_3, &ids)).unwrap();
        assert_eq!(event.opcode, 131);
        assert!(event.body.windows(8).any(|bytes| bytes == b"62 63 84"));
    }

    #[test]
    fn command_matches_both_original_encoders_and_decoders() {
        // Original outer/body codecs: S2 1a69ac0/1a59800, S3 1a72ae0/1a71df0. Only external
        // I/O, allocation and the ID-table interface were mocked.
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        for (build, expected) in [(&SEASON_2, fixture!("season2-practice-layer")),
                                  (&SEASON_3, fixture!("season3-mutex-layer-format"))] {
            let event = Message::parse(&force_sync(build, &[64, 65, 96], &ids)).unwrap();
            assert_eq!(event.opcode, build.events.generic_command);
            assert_eq!(event.body, expected);
        }
    }
}
