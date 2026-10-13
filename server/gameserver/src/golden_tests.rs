//! Byte-exact snapshots of everything the server sends, frozen before refactoring.
//! Regenerate only for an intended wire change: XD_UPDATE_GOLDEN=1 cargo test golden.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::build::{BUILDS, Build};
use crate::eventlog::hex;
use crate::events::{self, LocalPlayer};
use crate::matchmaking::SessionToken;
use crate::practice::InputClock;
use crate::protocol;
use crate::serializer::{Id, IdTable};
use crate::{match_info, playlists};

fn decode(text: &str) -> Vec<u8> {
    let text = text.trim();
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}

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

#[derive(Clone, Copy)]
enum WorldKind { Menu, Match, Practice }

/// Mirrors the stream-2 bootstrap in session::serve.
fn bootstrap(build: &Build, kind: WorldKind) -> (IdTable, Vec<u8>) {
    let practice = matches!(kind, WorldKind::Practice);
    let menu = matches!(kind, WorldKind::Menu);
    let map = Id::from_guid(if menu { "4F163D6C5F4EF4320002F198D055DBDC" } else { "3668D4135E956C9F00031B698F4DFE2F" }).unwrap();
    let player = if practice { LocalPlayer::TRAINING } else { LocalPlayer::DEFAULT };
    let lists = if menu && build.events.playlists.is_some() { playlists::local(build) } else { Vec::new() };
    let mut ids = IdTable::default();
    let mut wanted = events::world_info_ids(build, map, &player);
    wanted.extend(playlists::ids(&lists));
    if practice {
        wanted.extend(match_info::practice_ids());
    }
    let added = ids.add(&wanted);
    let mut out = [events::id_table(build, &added), events::world_info(build, map, &player, menu, &ids)].concat();
    if let Some(event) = playlists::event(build, &lists, &ids).filter(|_| !lists.is_empty()) {
        out.extend(event);
    }
    out.extend(SessionToken::fixed("golden-matchmaking-token").response(build, &[], &ids).unwrap());
    (ids, out)
}

fn lines(label: &str, bytes: &[u8], out: &mut String) {
    let mut reader = protocol::MessageReader::default();
    reader.push(bytes);
    while let Some(raw) = reader.next_raw().unwrap() {
        writeln!(out, "{label} {}", hex(&raw)).unwrap();
    }
}

#[test]
fn golden_bootstrap_announcements() {
    for build in BUILDS {
        for (kind, name) in [(WorldKind::Menu, "menu"), (WorldKind::Match, "match"), (WorldKind::Practice, "practice")] {
            let mut out = String::new();
            lines("announce", &bootstrap(build, kind).1, &mut out);
            check(&format!("{}-bootstrap-{name}", build.name), &out);
        }
    }
}

#[test]
fn golden_practice_flow() {
    let season2_inputs = [
        include_str!("../test/fixtures/season2-practice-input.hex"),
        include_str!("../test/fixtures/season2-faction-input-0.hex"),
        include_str!("../test/fixtures/season2-faction-input-1.hex"),
        include_str!("../test/fixtures/season2-landing-input.hex"),
    ];
    let season3_inputs = ["60020001ff830e0092ae0600000000000000e80700000000bb012cbe94f61c3e00000000000000000000000000007f0008"];
    for build in BUILDS {
        let (ids, _) = bootstrap(build, WorldKind::Practice);
        let player = LocalPlayer::DEFAULT.entity;
        let mut clock = InputClock::default();
        let mut out = String::new();
        let inputs: &[&str] = if build.app_build_id == "s02_65" { &season2_inputs } else { &season3_inputs };
        // Input before PlayerReady, then the ready/selection sequence, then live input.
        let first = protocol::parse_message(&decode(inputs[0])).unwrap();
        match clock.checkpoint(build, &first.body, player, &ids, 1000) {
            Ok(Some(reply)) => lines("input-before-ready", &reply, &mut out),
            Ok(None) => writeln!(out, "input-before-ready none").unwrap(),
            Err(error) => writeln!(out, "input-before-ready error {error:#}").unwrap(),
        }
        lines("ready", &clock.enter_world(build, player, &ids, 2100).unwrap(), &mut out);
        assert!(clock.enter_world(build, player, &ids, 2200).is_none());
        let loadout = Id { low: 17029637830952058408, high: 844462955212494 };
        lines("loadout", &clock.select_loadout(build, loadout, &ids).unwrap(), &mut out);
        assert!(clock.select_loadout(build, loadout, &ids).is_none());
        for (index, input) in inputs.iter().enumerate() {
            let message = protocol::parse_message(&decode(input)).unwrap();
            for repeat in 0..2 {
                let label = format!("input{index}.{repeat}");
                match clock.checkpoint(build, &message.body, player, &ids, 3000 + 100 * index as u64) {
                    Ok(Some(reply)) => lines(&label, &reply, &mut out),
                    Ok(None) => writeln!(out, "{label} none").unwrap(),
                    Err(error) => writeln!(out, "{label} error {error:#}").unwrap(),
                }
            }
        }
        writeln!(out, "character {:?}", clock.selected_character()).unwrap();
        check(&format!("{}-practice-flow", build.name), &out);
    }
}
