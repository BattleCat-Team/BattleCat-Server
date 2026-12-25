//! Byte-exact wire fixtures. Regenerate only for intentional protocol changes.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::build::{all, Codec};
use crate::game::world::{World, WorldKind};
use crate::tickets::MatchmakingToken;
use crate::wire::{FrameReader, Id, hex};

fn check(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("test/golden").join(format!("{name}.txt"));
    if std::env::var_os("XD_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("missing golden file {}", path.display()));
    assert_eq!(actual, expected.replace("\r\n", "\n"), "wire output changed: {name}");
}

fn lines(label: &str, frames: &[u8], out: &mut String) {
    let mut reader = FrameReader::default();
    reader.push(frames);
    while let Some(frame) = reader.next_frame().unwrap() {
        writeln!(out, "{label} {}", hex::encode(&frame)).unwrap();
    }
}

fn world(kind: WorldKind) -> World {
    World { kind, map: crate::content::get().map(if kind == WorldKind::Menu { "bc_frontend" } else { "ubermap_alpha" }).unwrap() }
}

fn token() -> MatchmakingToken {
    MatchmakingToken::fixed("golden-matchmaking-token")
}

#[test]
fn golden_bootstrap_announcements() {
    for build in all() {
        for (kind, name) in [(WorldKind::Menu, "menu"), (WorldKind::Match, "match"), (WorldKind::Practice, "practice")] {
            let mut out = String::new();
            lines("announce", &world(kind).bootstrap(build, &token(), &crate::backend::PlayerData::default(), world(kind).player(build), &crate::game::playlists::defaults(build)).unwrap().1, &mut out);
            check(&format!("{}-bootstrap-{name}", build.name), &out);
        }
    }
}

#[test]
fn golden_match_loading_flow() {
    use crate::game::{gameplay::Gameplay, loadout::LoadoutId, match_world};
    for build in all() {
        let plan = match_world::test_plan(build, 1, 1, 0, 12);
        let world = World { kind: WorldKind::Match, map: plan.map.world };
        let (mut ids, bootstrap) = world.bootstrap_match(build, &token(), &crate::backend::PlayerData::default(), plan, plan.spawn, false, Some(plan.team), &crate::tickets::Player { profile: "12345678-1234-5678-9012-345678901234".into(), name: "MatchPlayer".into() }).unwrap();
        let mut game = Gameplay::for_match(plan, Default::default());
        let mut out = String::new();
        lines("announce", &bootstrap, &mut out);
        lines("ready", &game.on_player_ready(build, &ids, 0).unwrap(), &mut out);
        lines("loadout", &game.on_loadout(build, LoadoutId::Custom(0), &mut ids).unwrap().unwrap(), &mut out);
        let initial = if build.codec == crate::build::Codec::Season2 { fixture!("season2-faction-input-0") }
            else { fixture!("season3-match-initial-faction-input") };
        let initial = crate::wire::Message::parse(&initial).unwrap();
        lines("character", &game.on_input(build, &initial.body, &mut ids, 100).unwrap().unwrap(), &mut out);
        lines("respawn", &game.respawn(build, plan.spawn, &mut ids, 1000).unwrap(), &mut out);
        check(&format!("{}-match-loading", build.name), &out);
    }
}

#[test]
fn golden_practice_flow() {
    use crate::game::gameplay::Gameplay;
    let season2_inputs = [
        fixture!("season2-practice-input"),
        fixture!("season2-faction-input-0"),
        fixture!("season2-faction-input-1"),
        fixture!("season2-landing-input"),
    ];
    let season3_inputs = [hex::decode(
        "60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008").unwrap()];
    for build in all() {
        let practice = world(WorldKind::Practice);
        let (mut ids, _) = practice.bootstrap(build, &token(), &crate::backend::PlayerData::default(), practice.player(build), &crate::game::playlists::defaults(build)).unwrap();
        let inputs: &[Vec<u8>] = if build.codec == Codec::Season2 { &season2_inputs } else { &season3_inputs };
        let body = |frame: &[u8]| crate::wire::Message::parse(frame).unwrap().body;
        let mut practice = Gameplay::default();
        let mut out = String::new();
        let record = |label: &str, result: anyhow::Result<Option<Vec<u8>>>, out: &mut String| match result {
            Ok(Some(reply)) => lines(label, &reply, out),
            Ok(None) => writeln!(out, "{label} none").unwrap(),
            Err(error) => writeln!(out, "{label} error {error:#}").unwrap(),
        };
        // Input before PlayerReady, then the ready/selection sequence, then live input after each tick.
        record("input-before-ready", practice.on_input(build, &body(&inputs[0]), &mut ids, 1000), &mut out);
        lines("ready", &practice.on_player_ready(build, &ids, 2100).unwrap(), &mut out);
        assert!(practice.on_player_ready(build, &ids, 2200).is_none());
        let loadout = Id { low: 17029637830952058408, high: 844462955212494 };
        lines("loadout", &practice.on_loadout(build, loadout.into(), &mut ids).unwrap().unwrap(), &mut out);
        assert!(practice.on_loadout(build, loadout.into(), &mut ids).unwrap().is_none());
        for (index, input) in inputs.iter().enumerate() {
            for repeat in 0..2 {
                let now = 3000 + 100 * index as u64;
                lines(&format!("tick{index}.{repeat}"), &practice.tick(build, &mut ids, now), &mut out);
                let result = practice.on_input(build, &body(input), &mut ids, now);
                record(&format!("input{index}.{repeat}"), result, &mut out);
            }
        }
        writeln!(out, "character {:?}", practice.player.character()).unwrap();
        check(&format!("{}-practice-flow", build.name), &out);
    }
}
