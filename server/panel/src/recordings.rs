//! Lists of recorded matches. A replay viewer whose address is in XD_REPLAY_VIEWER opens them in the browser.
use std::time::{Duration, Instant};

use eframe::egui::{self, RichText};
use serde::Deserialize;
use serde_json::Value;

use crate::admin::{Admin, Purpose};
use crate::app::{GREEN, RED};

const POLL: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
struct Recording {
    name: String,
    #[serde(rename = "match")]
    id: String,
    map: String,
    mode: String,
    started: String,
    seconds: u32,
    bytes: u64,
    running: bool,
    complete: bool,
    players: Vec<Player>,
}

#[derive(Deserialize)]
struct Player {
    name: String,
    profile: String,
    kills: u32,
    deaths: u32,
    /// Hits with automatic weapons and pistols, and those on the head.
    hits: u32,
    heads: u32,
    flags: Vec<Flag>,
}

#[derive(Deserialize)]
struct Flag { text: String }

/// The recordings one console command finds.
#[derive(Default)]
pub struct Recordings {
    command: String,
    found: Option<Result<Vec<Recording>, String>>,
    polled: Option<Instant>,
}

impl Recordings {
    pub fn poll(&mut self, admin: &Admin, command: &str) {
        if self.command != command { *self = Self { command: command.to_owned(), ..Self::default() }; }
        if self.polled.is_some_and(|at| at.elapsed() < POLL) { return; }
        self.polled = Some(Instant::now());
        admin.send(Purpose::Recordings(command.to_owned()), command);
    }

    pub fn receive(&mut self, command: &str, result: &Result<Value, String>) {
        if self.command != command { return; }
        self.found = Some(result.clone().and_then(|list| serde_json::from_value(list).map_err(|error| error.to_string())));
    }

    /// The button that opens a running match, if the server records it.
    pub fn watch_match(&self, ui: &mut egui::Ui, id: &str) {
        let recording = self.found.iter().flatten().flatten().find(|recording| recording.id == id);
        if let Some(recording) = recording { watch(ui, recording, None); }
    }

    /// Opens a flagged match around its recorded position.
    pub fn watch_flagged(&self, ui: &mut egui::Ui, match_id: &str, profile: &str, at: Option<u64>) {
        let Some(recording) = self.found.iter().flatten().flatten().find(|recording| same_match(&recording.id, match_id)) else {
            ui.add_enabled(false, egui::Button::new("Watch flagged moment"))
                .on_hover_text("The matching recording is not available on this server.");
            return;
        };
        let Some(viewer) = viewer() else {
            ui.add_enabled(false, egui::Button::new("Watch flagged moment"))
                .on_hover_text("Set XD_REPLAY_VIEWER to enable replay playback.");
            return;
        };
        if ui.button("Watch flagged moment").on_hover_text("Open 15 seconds before and after the flagged moment.").clicked() {
            ui.ctx().open_url(egui::OpenUrl::new_tab(address_at(&viewer, &recording.name, profile, at)));
        }
    }

    /// `profile` is the player whose matches these are.
    pub fn show(&self, ui: &mut egui::Ui, profile: Option<&str>) {
        let recordings = match &self.found {
            None => { ui.weak("Loading…"); return; }
            Some(Err(error)) => { ui.weak(format!("No recordings: {error}.")); return; }
            Some(Ok(recordings)) if recordings.is_empty() => { ui.weak("No recorded matches."); return; }
            Some(Ok(recordings)) => recordings,
        };
        if viewer().is_none() { ui.weak("Set XD_REPLAY_VIEWER to the address of a replay viewer to watch them."); }
        egui::Grid::new(("recordings", profile)).striped(true).spacing([18.0, 6.0]).show(ui, |ui| {
            for title in ["", "Started (UTC)", "Map", "Mode", "Length"] { ui.strong(title); }
            for title in if profile.is_some() { &["K / D", "Head hits", "Anti-cheat"][..] } else { &["Size", "Players"] } { ui.strong(*title); }
            ui.end_row();
            for recording in recordings {
                watch(ui, recording, profile);
                ui.label(recording.started.get(..16).unwrap_or(&recording.started).replace('T', " "));
                ui.label(&recording.map);
                ui.label(&recording.mode);
                ui.horizontal(|ui| {
                    ui.label(crate::app::minutes_seconds(recording.seconds));
                    if recording.running { ui.colored_label(GREEN, "live"); }
                    else if !recording.complete { ui.weak("cut off").on_hover_text("The match or the server stopped before the match was decided."); }
                });
                match profile {
                    Some(profile) => player(ui, recording.players.iter().filter(|player| player.profile == profile)),
                    None => {
                        ui.label(format!("{:.1} MB", recording.bytes as f64 / 1e6));
                        ui.horizontal(|ui| for (index, player) in recording.players.iter().enumerate() {
                            if index > 0 { ui.weak("·"); }
                            let name = RichText::new(&player.name);
                            if player.flags.is_empty() { ui.label(name); }
                            else { ui.label(name.color(RED)).on_hover_text(texts(&player.flags)); }
                        });
                    }
                }
                ui.end_row();
            }
        });
    }
}

/// Whether two IDs name one match: recordings write it as the proxy does, with dashes, anti-cheat flags without.
fn same_match(a: &str, b: &str) -> bool {
    let digits = |id: &str| id.chars().filter(|&c| c != '-').map(|c| c.to_ascii_lowercase()).collect::<String>();
    digits(a) == digits(b)
}

/// A player who left and came back is in the recording once per stay.
fn player<'a>(ui: &mut egui::Ui, stays: impl Iterator<Item = &'a Player> + Clone) {
    let sum = |value: fn(&Player) -> u32| stays.clone().map(value).sum::<u32>();
    ui.label(format!("{} / {}", sum(|player| player.kills), sum(|player| player.deaths)));
    let (hits, heads) = (sum(|player| player.hits), sum(|player| player.heads));
    if hits == 0 { ui.weak("–"); } else { ui.label(format!("{heads} of {hits} ({:.0} %)", f64::from(heads) / f64::from(hits) * 100.0)); }
    ui.vertical(|ui| for flag in stays.flat_map(|player| &player.flags) { ui.add(egui::Label::new(RichText::new(&flag.text).color(RED)).extend()); });
}

fn texts(flags: &[Flag]) -> String { flags.iter().map(|flag| flag.text.as_str()).collect::<Vec<_>>().join("\n") }

fn viewer() -> Option<String> { std::env::var("XD_REPLAY_VIEWER").ok().filter(|address| !address.is_empty()) }

fn watch(ui: &mut egui::Ui, recording: &Recording, profile: Option<&str>) {
    let Some(viewer) = viewer() else { ui.label(""); return; };
    let (label, hint) = if recording.running { ("Watch live", "Opens the match in the browser, about ten seconds behind.") } else { ("Watch", "Opens the replay in the browser.") };
    if ui.button(label).on_hover_text(hint).clicked() {
        ui.ctx().open_url(egui::OpenUrl::new_tab(address(&viewer, &recording.name, profile)));
    }
}

/// The viewer's page for a recording, following `profile`.
fn address(viewer: &str, name: &str, profile: Option<&str>) -> String {
    let player = profile.map(|profile| format!("/{profile}")).unwrap_or_default();
    format!("{}/#{name}{player}", viewer.trim_end_matches('/'))
}

fn address_at(viewer: &str, name: &str, profile: &str, at: Option<u64>) -> String {
    let Some(at) = at else { return address(viewer, name, Some(profile)); };
    let start = at.saturating_sub(15);
    let end = at.saturating_add(15);
    format!("{}/#{}/{}?start={start}&end={end}&view=eyes", viewer.trim_end_matches('/'), name, profile)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_late_answer_to_another_search_is_ignored() {
        let mut recordings = Recordings { command: "recordings b".into(), ..Recordings::default() };
        recordings.receive("recordings a", &Ok(json!([])));
        assert!(recordings.found.is_none());
        recordings.receive("recordings b", &Ok(json!([{"name": "n", "match": "m", "map": "arena", "mode": "tdm", "started": "2026-01-01T00:00:00Z",
            "seconds": 5, "bytes": 9, "running": true, "complete": false, "bots": 3, "players": [{"name": "A", "profile": "p", "team": "alpha",
            "kills": 1, "deaths": 2, "hits": 3, "heads": 1, "flags": [{"kind": "headshots", "text": "why"}]}]}])));
        assert_eq!(recordings.found.unwrap().unwrap()[0].players[0].flags[0].text, "why");
    }

    #[test]
    fn a_flag_finds_the_recording_of_its_match() {
        assert!(same_match("89995d21-8f4e-402d-bcd7-90acfa0efaa5", "89995D218F4E402DBCD790ACFA0EFAA5"));
        assert!(!same_match("89995d21-8f4e-402d-bcd7-90acfa0efaa5", "89995D218F4E402DBCD790ACFA0EFAA6"));
    }

    #[test]
    fn addresses_name_the_recording_and_the_player_to_follow() {
        assert_eq!(address("http://127.0.0.1:8790", "a_b", None), "http://127.0.0.1:8790/#a_b");
        assert_eq!(address("http://127.0.0.1:8790/", "a_b", Some("p-1")), "http://127.0.0.1:8790/#a_b/p-1");
        assert_eq!(address_at("http://127.0.0.1:8790/", "a_b", "p-1", Some(20)), "http://127.0.0.1:8790/#a_b/p-1?start=5&end=35&view=eyes");
    }
}
