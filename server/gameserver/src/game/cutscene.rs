//! Cutscenes baked in the map, played through each client's cutscene component (event 115).

use crate::build::Build;
use crate::wire::{Id, IdTable, Writer};

/// Cutscene commands (Xbox `142148ed0`, S3 `142e2c0`); other values set the cutscene's state. The component starts
/// every registered cutscene at state 0 and plays one only from states 1 and 2.
const AVAILABLE: u8 = 1;
const STOP: u8 = 3;
/// Queues the cutscene: the client plays the nearest sequence entity using it once its timeline is loaded.
const PLAY: u8 = 4;

/// Plays the cutscene with these props and agents bound to its slots in order.
pub fn play(build: &Build, cutscene: Id, props: &[Id], agents: &[Id], ids: &IdTable) -> Vec<u8> {
    let mut frames = change(build, ids, cutscene, AVAILABLE, None);
    frames.extend(change(build, ids, cutscene, PLAY, Some((props, agents))));
    frames
}

pub fn stop(build: &Build, cutscene: Id, ids: &IdTable) -> Vec<u8> {
    change(build, ids, cutscene, STOP, None)
}

fn change(build: &Build, ids: &IdTable, cutscene: Id, command: u8, bindings: Option<(&[Id], &[Id])>) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(cutscene);
    w.byte(command);
    w.boolean(bindings.is_some());
    if let Some((props, agents)) = bindings {
        // RShared_SequenceBindings (Xbox `14189ac90`).
        for list in [props, agents] {
            w.uint(list.len() as u32);
            for id in list { w.id(*id); }
        }
    }
    w.into_message(build.events.cutscene_change.expect("a build with cutscenes"))
}
