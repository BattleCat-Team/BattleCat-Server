use crate::build::Build;
use crate::protocol;
use crate::serializer::{Id, IdTable, Writer};

pub fn practice(build: &Build, ids: &IdTable) -> Vec<u8> {
    if build.practice_mutex_layers.is_empty() {
        return Vec::new();
    }
    sync(build, build.practice_mutex_layers, ids)
}

fn sync(build: &Build, layers: &[u16], ids: &IdTable) -> Vec<u8> {
    // The command uses indices in the world manager's name table, not the
    // map's MultiStateStage. S2: 64=Practice, 65=weather, 96=high-quality weather.
    let argument = layers.iter().map(u16::to_string).collect::<Vec<_>>().join(" ");
    let mut w = Writer::with_ids(ids);
    w.empty();
    w.string("ForceSyncMutexLayers");
    w.int(0);
    w.string(&argument);
    w.id(Id::NULL);
    w.empty();
    protocol::message(build.events.generic_command, &w.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unverified_mutex_indices_do_not_activate_other_season3_layers() {
        assert!(practice(&crate::build::BETA, &IdTable::default()).is_empty());
        assert_ne!(crate::build::SEASON_2.practice_mutex_layers, &[18]);
    }

    #[test]
    fn mutex_layer_command_matches_both_original_encoders_and_decoders() {
        // Original outer/body codecs: S2 1a69ac0/1a59800, S3 1a72ae0/1a71df0.
        // Fixtures preserve native collection, string and numeric codecs; only
        // external I/O, allocation and the ID-table interface were mocked.
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        for (build, fixture) in [
            (&crate::build::SEASON_2, include_str!("../test/fixtures/season2-practice-layer.hex")),
            (&crate::build::BETA, include_str!("../test/fixtures/season3-mutex-layer-format.hex")),
        ] {
            let text = fixture.trim();
            let expected: Vec<_> = (0..text.len()).step_by(2)
                .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect();
            let layers: &[u16] = &[64, 65, 96];
            let event = protocol::parse_message(&sync(build, layers, &ids)).unwrap();
            assert_eq!(event.opcode, build.events.generic_command);
            assert_eq!(event.body, expected);
        }
    }
}
