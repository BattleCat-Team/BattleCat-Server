//! Season 3's own form of movement records.

use anyhow::ensure;

use super::movement::{Action, COMPLETE, State, WHOLE_LIST};
use crate::wire::{Reader, Writer};

const PUSH: u8 = 1;
const TURN: u8 = 2;
const POSITION: u8 = 4;
const STANCE: u8 = 8;
const LEAN: u8 = 16;
const BUTTONS: u8 = 32;
pub const ACTIONS: u8 = 64;
pub const HEALTH: u8 = 128;

/// A record up to its action list. Fields the record leaves out stay zero.
pub fn read_head(r: &mut Reader, base: i64) -> anyhow::Result<State> {
    let mut state = State { flags: r.byte()?, ..State::default() };
    let sequence = r.uint()?;
    ensure!(sequence & 1 != 0, "a relayed sequence is absolute");
    state.sequence = (sequence >> 1) as i32;
    state.delta = r.uint()?;
    state.clock = base.wrapping_add(i64::from(r.int()?));
    if state.flags & PUSH != 0 { for value in &mut state.push { *value = r.int()?; } }
    if state.flags & TURN != 0 {
        let heading = r.bytes(2)?;
        state.turn = [i32::from(u16::from_le_bytes([heading[0], heading[1]])), r.int()?, r.uint()? as i32];
    }
    if state.flags & POSITION != 0 { for value in &mut state.position { *value = r.f32()?.to_bits(); } }
    if state.flags & LEAN != 0 { for value in &mut state.lean { *value = r.f32()?.to_bits(); } }
    if state.flags & HEALTH != 0 { state.health = r.int()?; }
    if state.flags & STANCE != 0 { state.stance = r.byte()?; }
    if state.flags & BUTTONS != 0 { state.buttons = r.byte()?; }
    Ok(state)
}

/// Fills in what a record leaves out from the record it builds on.
pub fn fill(state: &mut State, before: &State) {
    if state.flags & PUSH == 0 { state.push = before.push; }
    if state.flags & TURN == 0 { state.turn = before.turn; }
    if state.flags & POSITION == 0 { state.position = before.position; }
    if state.flags & LEAN == 0 { state.lean = before.lean; }
    if state.flags & HEALTH == 0 { state.health = before.health; }
    if state.flags & STANCE == 0 { state.stance = before.stance; }
    if state.flags & BUTTONS == 0 { state.buttons = before.buttons; }
}

/// Makes a record name every field itself.
pub fn complete(state: &mut State) { (state.flags, state.delta) = (COMPLETE, 0); }

/// Writes a record; `last` is its trailing byte.
pub fn write(w: &mut Writer, base: i64, state: &State, actions: &[Action], last: u8) {
    w.byte(state.flags);
    w.uint((state.sequence as u32) << 1 | 1);
    w.uint(state.delta);
    w.int(state.clock.wrapping_sub(base) as i32);
    let bits = |w: &mut Writer, values: &[u32; 3]| for value in values { w.raw(&value.to_le_bytes()); };
    if state.flags & PUSH != 0 { for value in state.push { w.int(value); } }
    if state.flags & TURN != 0 {
        w.raw(&(state.turn[0] as u16).to_le_bytes());
        w.int(state.turn[1]);
        w.uint(state.turn[2] as u32);
    }
    if state.flags & POSITION != 0 { bits(w, &state.position); }
    if state.flags & LEAN != 0 { bits(w, &state.lean); }
    if state.flags & HEALTH != 0 { w.int(state.health); }
    if state.flags & STANCE != 0 { w.byte(state.stance); }
    if state.flags & BUTTONS != 0 { w.byte(state.buttons); }
    if state.flags & ACTIONS != 0 {
        if let [Action { index: WHOLE_LIST, bytes, .. }] = actions { w.raw(bytes); } else {
            w.byte(u8::try_from(actions.len()).expect("at most a record's actions"));
            for action in actions { write_action(w, action); }
        }
    }
    w.byte(last);
}

fn write_action(w: &mut Writer, action: &Action) {
    w.u16(action.index);
    let mut at = 0;
    for (place, bit) in &action.bits {
        let place = usize::from(*place).clamp(at, action.bytes.len());
        w.raw(&action.bytes[at..place]);
        w.boolean(*bit);
        at = place;
    }
    w.raw(&action.bytes[at..]);
}
