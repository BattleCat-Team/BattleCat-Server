//! Team Elimination's trophy (`scr_pvp_tdm`, "Trophy Handling"): a script prop at the map's `SKM_Mid` that appears
//! late in each round. A soldier who touches it wins the round for their team.

use crate::build::Build;
use crate::wire::{Id, IdTable, Writer};
use super::skills::{Argument, StartRequest};
use super::team::Team;
use super::world::LOCAL_PLAYER;

/// The trophy prop, session-scoped.
pub const PROP: Id = Id { low: 0x8_0000_0000, ..LOCAL_PLAYER };
/// `scr_pvp_gamemode_objectivemarker`, which spawns `bc_debug_objective_marker` over the trophy.
const MARKER_SCRIPT: Id = Id { low: 0x8778_CD36_6102_5C1F, high: 0x0004_B296_C983_05A6 }; // 8778CD3661025C1F0004B296C98305A6
/// Object state and removal section of script prop spawns (container section 4, `D1C0C10`).
const PROP_SPAWNS: u32 = 8;

/// The `DynamicPropSpawnInfo` key of a prop spawn: the client's LCG over the lowercase name (`DE4F6C0`).
pub fn prop_spawn_type(name: &str) -> u32 {
    name.bytes().fold(0u32, |hash, byte| (hash ^ u32::from(byte.to_ascii_lowercase())).wrapping_mul(214_013).wrapping_add(2_531_011))
}

/// The marker graph of the round's trophy, a fresh instance each round.
pub fn marker(round: i32) -> Id {
    Id { low: 0x8_0001_0000 | (round as u64 & 0xFFFF), ..LOCAL_PLAYER }
}

pub fn ids(round: i32) -> [Id; 3] {
    [PROP, MARKER_SCRIPT, marker(round)]
}

/// Creates the trophy: `SkirmishFlag` (`game_mode_trophy_xdefiant_v01`).
pub fn spawn(build: &Build, position: [f32; 3], ids: &IdTable) -> Vec<u8> {
    spawn_props(build, "SkirmishFlag", &[(PROP, position)], ids)
}

/// Creates script props of the `DynamicPropSpawnInfo` named `name`.
pub fn spawn_props(build: &Build, name: &str, props: &[(Id, [f32; 3])], ids: &IdTable) -> Vec<u8> {
    let props: Vec<_> = props.iter().map(|&(prop, position)| (prop, position, 0.)).collect();
    spawn_turned_props(build, name, &props, ids)
}

/// `spawn_props` for props that each face a yaw.
pub fn spawn_turned_props(build: &Build, name: &str, props: &[(Id, [f32; 3], f32)], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    write_spawn(&mut w, name, props);
    w.into_message(build.events.object_state)
}

/// Prop spawn records (96 bytes, `D8703E0`): UID, position, rotation in radians (yaw, pitch, roll), scale, spawn type, a flag the
/// loader passes on and an optional name.
fn write_spawn(w: &mut Writer<'_>, name: &str, props: &[(Id, [f32; 3], f32)]) {
    w.uint(0); // Persistent state group.
    w.uint(PROP_SPAWNS);
    w.uint(u32::try_from(props.len()).expect("prop count"));
    for &(prop, position, yaw) in props {
        w.id(prop);
        for value in position.into_iter().chain([yaw, 0., 0.]).chain([1.; 3]) { w.float(value); }
        w.uint(prop_spawn_type(name));
        w.boolean(false);
        w.string("");
    }
    w.boolean(false); // Outer event flag.
}

pub fn remove(build: &Build, ids: &IdTable) -> Vec<u8> {
    remove_props(build, &[PROP], ids)
}

pub fn remove_props(build: &Build, props: &[Id], ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    write_removal(&mut w, props);
    w.into_message(build.events.object_removal)
}

fn write_removal(w: &mut Writer<'_>, props: &[Id]) {
    w.uint(0); // State group of the creation.
    w.uint(PROP_SPAWNS);
    w.uint(u32::try_from(props.len()).expect("prop count"));
    for &prop in props { w.id(prop); }
    w.boolean(false); // Outer event flag.
}

/// The trophy as a collectable game-mode prop, which the HUD's "Is Trophy Available" reads; inactive removes it.
pub fn dynamic_prop(build: &Build, active: bool, seconds_left: u32, ids: &IdTable) -> Vec<u8> {
    dynamic_props(build, &[PROP], active, seconds_left, ids)
}

/// Collectable game-mode props that both teams may collect; inactive removes them.
pub fn dynamic_props(build: &Build, props: &[Id], active: bool, seconds_left: u32, ids: &IdTable) -> Vec<u8> {
    team_props(build, props, active, seconds_left, &[Team::Alpha, Team::Bravo], ids)
}

/// `dynamic_props` that only `teams` may collect.
pub fn team_props(build: &Build, props: &[Id], active: bool, seconds_left: u32, teams: &[Team], ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.game_mode_dynamic_props else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    write_dynamic_props(&mut w, props, active, seconds_left, teams);
    w.into_message(event)
}

/// 56-byte records (`D1C7780`): the prop, the manager's index (graph pin 10), its lifetime in seconds (0 for none),
/// active, and the teams that may collect it as a 12-bit set; then no per-prop agent lists.
fn write_dynamic_props(w: &mut Writer<'_>, props: &[Id], active: bool, seconds_left: u32, teams: &[Team]) {
    let teams = teams.iter().fold(0u8, |set, &team| set | 1 << team as u8);
    w.uint(u32::try_from(props.len()).expect("prop count"));
    for &prop in props {
        w.id(prop);
        w.uint(0);
        w.uint(seconds_left);
        w.boolean(active);
        w.uint(12);
        w.raw(&[teams, 0]);
    }
    w.uint(0);
}

/// Starts the objective marker on `actor`, the recipient's own agent. The Init node takes one argument per data
/// pin, in its pin order: position, progression, three flags, locked, icon index (0, the trophy) and the text.
pub fn show_marker(build: &Build, actor: Id, round: i32, position: [f32; 3], ids: &IdTable) -> Vec<u8> {
    let argument = |type_name: &str, text: String| Argument { type_name: type_name.to_owned(), text };
    let [x, y, z] = position;
    let arguments = vec![
        argument("float3", format!("{x} {} {z}", y + 1.5)),
        argument("float", "0".to_owned()),
        argument("bool", "false".to_owned()),
        argument("bool", "false".to_owned()),
        argument("bool", "false".to_owned()),
        argument("bool", "false".to_owned()),
        argument("integer", "0".to_owned()),
        argument("string", "\"Trophy\"".to_owned()),
    ];
    StartRequest { actor, scripts: [MARKER_SCRIPT, Id::NULL, Id::NULL], instance: marker(round), arguments, flags: 0,
        reused_instance: false }.message(ids, build)
}

pub fn hide_marker(build: &Build, actor: Id, round: i32, ids: &IdTable) -> Vec<u8> {
    super::skills::stop(build, actor, marker(round), ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prop_spawn_types_match_the_scripts() {
        // ScriptPropSpawn PropSpawnTypeId values of scr_pvp_tdm and scr_pvp_gm_017.
        assert_eq!(prop_spawn_type("SkirmishFlag"), 112_315_442);
        assert_eq!(prop_spawn_type("GM_017_Prop") as i32, -1_739_977_932);
    }

    #[test]
    fn trophy_records_match_the_native_codecs() {
        let position = [-371.3674, 7.435, 221.5154];
        let mut w = Writer::default();
        write_spawn(&mut w, "SkirmishFlag", &[(PROP, position, 0.)]);
        assert_eq!(w.into_bytes(), fixture!("season3-trophy-prop-spawn-raw"));
        let mut w = Writer::default();
        write_removal(&mut w, &[PROP]);
        assert_eq!(w.into_bytes(), fixture!("season3-trophy-prop-remove-raw"));
        let mut w = Writer::default();
        write_dynamic_props(&mut w, &[PROP], true, 25, &[Team::Alpha, Team::Bravo]);
        assert_eq!(w.into_bytes(), fixture!("season3-trophy-dynamic-prop-raw"));
    }
}
