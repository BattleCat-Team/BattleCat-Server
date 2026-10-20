//! Persistent graph-input updates for existing map props.

use crate::build::Build;
use crate::wire::{Id, IdTable, Writer};

/// Persistent object state, field mask 4, containing prop records. Each graph input is
/// a native typed value serialized as a type name and JSON text, followed by its pin ID.
/// The client retains this state and also applies it if the prop finishes loading later.
/// This verified subset leaves fragment state and the optional owner at their defaults.
pub fn bool_inputs(build: &Build, props: &[Id], inputs: &[(i32, bool)], ids: &IdTable) -> Vec<u8> {
    let Some(delimiter) = build.events.prop_state.filter(|_| !props.is_empty()) else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.uint(0); // Persistent state group, not an input-action sequence.
    w.uint(4); // Prop-state collection only.
    w.uint(u32::try_from(props.len()).expect("prop count"));
    for &prop in props {
        w.id(prop);
        w.empty(); // Fragment state.
        w.uint(u32::try_from(inputs.len()).expect("input count"));
        for &(pin, value) in inputs {
            w.string("bool");
            w.string(if value { "true" } else { "false" });
            w.int(pin);
        }
        w.id(Id::NULL); // Optional owner.
        // Original 1c62c10 defaults; booleans share a byte across all prop records.
        w.boolean(true);
        w.boolean(false);
        w.boolean(true);
    }
    w.boolean(false); // Outer event flag.
    w.into_message(delimiter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::wire::Message;

    #[test]
    fn target_updates_match_original_encoder_and_decoder_fixtures() {
        let targets = &season2().practice.range_targets;
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        ids.add(targets);
        for (props, fixture) in [(&targets[..1], fixture!("season2-practice-target-state")),
                                 (targets, fixture!("season2-practice-targets-state"))] {
            let frame = bool_inputs(season2(), props, &[(102, true), (103, true), (104, true)], &ids);
            let message = Message::parse(&frame).unwrap();
            assert_eq!(message.opcode, 40);
            assert_eq!(message.body, fixture);
        }
    }

    #[test]
    fn unverified_builds_and_empty_updates_send_nothing() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        assert!(bool_inputs(season3(), &season2().practice.range_targets, &[(102, true)], &ids).is_empty());
        assert!(bool_inputs(season2(), &[], &[(102, true)], &ids).is_empty());
    }
}
