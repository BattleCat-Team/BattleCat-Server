//! Native world streaming tags and the Practice layer command.

use crate::build::Build;
use crate::wire::{Id, IdTable, Writer};

/// Enable map tags without clearing DEFAULT/STATIC or other already loaded tags.
pub(super) fn activate(build: &Build, tags: &[u16]) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(tags.len() as u32);
    for &tag in tags { w.int(i32::from(tag)); }
    w.empty(); // Nothing disabled.
    w.boolean(false); // Retain the current tag set.
    w.into_message(build.events.stream_tags)
}

/// Enables the build's Practice layers; empty while they are unverified for the build.
pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    if build.practice.mutex_layers.is_empty() {
        return Vec::new();
    }
    force_sync(build, &build.practice.mutex_layers, ids)
}

/// The argument lists indices in the world manager's layer-name table, not the map's
/// MultiStateStage numbers.
pub(super) fn force_sync(build: &Build, layers: &[u16], ids: &IdTable) -> Vec<u8> {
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
    use crate::build::{season2, season3};
    use crate::wire::Message;

    #[test]
    fn arena_activation_preserves_existing_tags_and_matches_both_original_codecs() {
        for (build, expected) in [(season2(), fixture!("season2-arena-stream-tags")),
            (season3(), fixture!("season3-arena-stream-tags"))] {
            let plan = super::super::match_world::test_plan(build, 1, 0, 0, 2);
            let packet = Message::parse(&activate(build, &plan.loading.stream_tags)).unwrap();
            assert_eq!(packet.opcode, build.events.stream_tags);
            assert_eq!(packet.body, expected);
            assert_eq!(&packet.body[packet.body.len() - 2..], &[0, 0], "no tags disabled and no reset");
        }
    }

    #[test]
    fn season3_uses_its_own_layer_name_indices() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        let event = Message::parse(&practice(season3(), &ids)).unwrap();
        assert_eq!(event.opcode, 131);
        assert!(event.body.windows(8).any(|bytes| bytes == b"62 63 84"));
    }

    #[test]
    fn command_matches_both_original_encoders_and_decoders() {
        // Original outer/body codecs: S2 1a69ac0/1a59800, S3 1a72ae0/1a71df0. Only external
        // I/O, allocation and the ID-table interface were mocked.
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        for (build, expected) in [(season2(), fixture!("season2-practice-layer")),
                                  (season3(), fixture!("season3-mutex-layer-format"))] {
            let event = Message::parse(&force_sync(build, &[64, 65, 96], &ids)).unwrap();
            assert_eq!(event.opcode, build.events.generic_command);
            assert_eq!(event.body, expected);
        }
    }
}
