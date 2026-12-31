//! Waiting lobbies and the host's map/mode plan, served by the proxy console.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32};
use serde::Deserialize;
use serde_json::Value;

use crate::admin::{Admin, Purpose};
use crate::recordings::Recordings;
use crate::scoreboard::{self, Board, Column, Pick};

#[derive(Default, Deserialize)]
struct Snapshot {
    catalogs: Vec<Catalog>,
    lobbies: Vec<Lobby>,
    running: Vec<RunningMatch>,
}

#[derive(Deserialize)]
pub(crate) struct Catalog {
    pub build: String,
    pub name: String,
    pub modes: Vec<Mode>,
    pub maps: Vec<Map>,
    pub playlists: Vec<crate::playlists::Playlist>,
    pub unavailable: Vec<crate::playlists::Unavailable>,
    pub features: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct Mode { pub key: String, pub name: String }

#[derive(Deserialize)]
pub(crate) struct Map { pub key: String, pub name: String, pub modes: Vec<String>, #[serde(default)] pub playable: Vec<String> }

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Lobby {
    id: String,
    build: String,
    mode: String,
    map: String,
    capacity: u32,
    minimum_players: u32,
    ready: bool,
    state: String,
    remaining_ms: u64,
    winner: Option<usize>,
    candidates: Vec<Candidate>,
    playlist: Option<String>,
    players: Vec<Player>,
    start_error: Option<String>,
    #[serde(default)]
    p2p: bool,
}

#[derive(Deserialize)]
struct RunningMatch {
    id: String,
    build: String,
    map: String,
    mode: String,
    capacity: usize,
    state: String,
    #[serde(default)]
    host: Option<String>,
    /// Of the extension VPS that runs it.
    #[serde(default)]
    region: Option<String>,
    players: Vec<MatchPlayer>,
}

#[derive(Deserialize)]
struct MatchPlayer { profile: String, name: String, team: usize, state: String }

#[derive(Deserialize)]
struct Candidate { map: Option<String>, mode: Option<String>, random: bool, votes: u32 }

#[derive(Deserialize)]
struct Player { profile: String, name: String }

#[derive(Clone, Copy, PartialEq, Eq)]
enum View { Live, Lobbies, Playlists, Recordings }

pub struct Matches {
    pub playlists: crate::playlists::Editor,
    view: View,
    /// Of the running matches, and those the Recordings view searches for.
    live_recordings: Recordings,
    recordings: Recordings,
    recordings_search: String,
    /// Live scoreboards of the game server and of the extension VPS workers.
    boards: Result<Vec<Board>, String>,
    worker_boards: Vec<Board>,
    sort: Column,
    /// One list of the players of all matches instead of a list per match.
    together: bool,
    snapshot: Snapshot,
    error: Option<String>,
    feedback: Option<(bool, String)>,
    polled: Option<Instant>,
    pending: bool,
    action: bool,
    selected: Option<String>,
    select_after_refresh: Option<String>,
    build: String,
    mode: String,
    map: String,
    capacity: u32,
    /// Time left to set for a running match, in seconds.
    time_left: u32,
}

impl Default for Matches {
    fn default() -> Self {
        Self { playlists: crate::playlists::Editor::default(), view: View::Live, live_recordings: Recordings::default(), recordings: Recordings::default(), recordings_search: String::new(), boards: Ok(Vec::new()), worker_boards: Vec::new(), sort: Column::Kills, together: false, snapshot: Snapshot::default(), error: None, feedback: None, polled: None, pending: false, action: false,
            selected: None, select_after_refresh: None, build: String::new(), mode: String::new(), map: String::new(), capacity: 12, time_left: 600 }
    }
}

impl Matches {
    pub fn poll(&mut self, admin: &Admin) {
        match self.view {
            View::Live => self.live_recordings.poll(admin, "recordings-live"),
            View::Recordings => self.recordings.poll(admin, format!("recordings {}", self.recordings_search.trim()).trim_end()),
            View::Lobbies | View::Playlists => {}
        }
        if !self.pending && self.polled.is_none_or(|at| at.elapsed() >= Duration::from_secs(1)) {
            self.pending = true;
            self.polled = Some(Instant::now());
            admin.send_proxy(Purpose::Matches, "matches");
            if self.view == View::Live {
                admin.send(Purpose::Scoreboards, "scoreboards");
                admin.send_proxy(Purpose::WorkerScoreboards, "extension-scoreboards");
            }
        }
    }

    pub fn receive(&mut self, result: Result<Value, String>, action: bool) {
        if action {
            self.action = false;
            self.polled = None;
            self.feedback = Some(match result {
                Ok(value) => {
                    if self.selected.is_none() { self.select_after_refresh = value["id"].as_str().map(str::to_owned); }
                    (true, "Lobby updated.".to_owned())
                }
                Err(error) => (false, error),
            });
            return;
        }
        self.pending = false;
        match result.and_then(|value| serde_json::from_value(value).map_err(|error| error.to_string())) {
            Ok(snapshot) => {
                let old_plan = self.selected.as_ref().and_then(|id| self.snapshot.lobbies.iter().find(|l| &l.id == id))
                    .map(|l| (l.mode.clone(), l.map.clone(), l.capacity));
                self.snapshot = snapshot;
                if let Some(lobby) = self.selected.as_ref().and_then(|id| self.snapshot.lobbies.iter().find(|l| &l.id == id))
                    && old_plan.is_some_and(|old| old != (lobby.mode.clone(), lobby.map.clone(), lobby.capacity)) {
                        self.mode.clone_from(&lobby.mode);
                        self.map.clone_from(&lobby.map);
                        self.capacity = lobby.capacity;
                }
                self.error = None;
                if let Some(id) = self.select_after_refresh.take()
                    && let Some(lobby) = self.snapshot.lobbies.iter().find(|lobby| lobby.id == id) {
                        self.selected = Some(id);
                        self.build.clone_from(&lobby.build);
                        self.mode.clone_from(&lobby.mode);
                        self.map.clone_from(&lobby.map);
                        self.capacity = lobby.capacity;
                }
                if self.selected.as_ref().is_some_and(|id| !self.snapshot.lobbies.iter().any(|lobby| &lobby.id == id)) {
                    self.selected = None;
                }
            }
            Err(error) => { self.error = Some(error); self.snapshot = Snapshot::default(); }
        }
    }

    pub fn receive_recordings(&mut self, command: &str, result: &Result<Value, String>) {
        self.live_recordings.receive(command, result);
        self.recordings.receive(command, result);
    }

    pub fn receive_scoreboards(&mut self, result: Result<Value, String>) { self.boards = result.and_then(scoreboard::parse); }

    /// Servers without extension VPS workers, or older ones, have none.
    pub fn receive_worker_scoreboards(&mut self, result: Result<Value, String>) {
        self.worker_boards = result.and_then(scoreboard::parse).unwrap_or_default();
    }

    /// `sessions` are the game-server sessions in matches, by profile; a running match's controls address one of them.
    /// `discord` holds the players' Discord IDs by profile.
    pub fn show(&mut self, ui: &mut egui::Ui, admin: &Admin, sessions: &[(String, u64)], discord: &HashMap<String, String>) -> Option<Pick> {
        ui.horizontal(|ui| {
            ui.heading("Matches");
            ui.add_space(12.0);
            let players: usize = self.snapshot.lobbies.iter().map(|lobby| lobby.players.len()).sum();
            ui.weak(format!("{players} players waiting"));
        });
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.view, View::Live, format!("Live matches ({})", self.snapshot.running.len()));
            ui.selectable_value(&mut self.view, View::Lobbies, format!("Lobbies ({})", self.snapshot.lobbies.len()));
            ui.selectable_value(&mut self.view, View::Playlists, "Playlists");
            ui.selectable_value(&mut self.view, View::Recordings, "Recordings");
        });
        ui.add_space(12.0);
        if let Some(error) = &self.error { ui.colored_label(Color32::LIGHT_RED, error); }
        if let Some((success, text)) = &self.feedback {
            ui.colored_label(if *success { Color32::LIGHT_GREEN } else { Color32::LIGHT_RED }, text);
            ui.add_space(8.0);
        }
        match self.view {
            View::Live => return self.live(ui, admin, sessions, discord),
            View::Playlists => { self.playlists.show(ui, admin, &self.snapshot.catalogs); return None; }
            View::Recordings => {
                ui.add(egui::TextEdit::singleline(&mut self.recordings_search).desired_width(300.0).hint_text("Player, profile ID, map, mode or match..."));
                ui.add_space(8.0);
                egui::ScrollArea::both().id_salt("recordings").auto_shrink([false, false]).show(ui, |ui| self.recordings.show(ui, None));
                return None;
            }
            View::Lobbies => {}
        }
        let list_width = (ui.available_width() * 0.35).clamp(250.0, 350.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(egui::vec2(list_width, ui.available_height()), egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.horizontal(|ui| {
                    ui.strong("Lobbies").on_hover_text("Players join a matching lobby automatically. A new one is created when needed.");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add_enabled(!self.action, egui::Button::new("+ New lobby")).clicked() {
                            self.selected = None;
                            self.capacity = 12;
                            self.feedback = None;
                        }
                    });
                });
                ui.add_space(8.0);
                if self.snapshot.lobbies.is_empty() && self.error.is_none() {
                    ui.weak("No players waiting.");
                }
                egui::ScrollArea::vertical().id_salt("match-list").show(ui, |ui| {
                    for lobby in &self.snapshot.lobbies {
                        let catalog = self.snapshot.catalogs.iter().find(|catalog| catalog.build == lobby.build).expect("lobby catalog");
                        let mode = &catalog.modes.iter().find(|mode| mode.key == lobby.mode).expect("lobby mode").name;
                        let map = &catalog.maps.iter().find(|map| map.key == lobby.map).expect("lobby map").name;
                        let selected = self.selected.as_ref() == Some(&lobby.id);
                        let fill = if selected { ui.visuals().selection.bg_fill } else { ui.visuals().faint_bg_color };
                        let response = egui::Frame::new().fill(fill).corner_radius(6.0).inner_margin(12.0).show(ui, |ui| {
                            ui.set_width((list_width - 28.0).max(0.0));
                            ui.horizontal(|ui| {
                                ui.strong(lobby.playlist.as_deref().unwrap_or(mode));
                                if lobby.p2p {
                                    ui.colored_label(Color32::from_rgb(240, 190, 90), "[P2P]");
                                } else {
                                    ui.colored_label(Color32::from_rgb(130, 195, 255), "[Dedicated]");
                                }
                            });
                            ui.label(format!("{} · {map}", catalog.label()));
                            ui.add_space(4.0);
                            ui.label(format!("{} / {} players · {}", lobby.players.len(), lobby.capacity, match lobby.state.as_str() {
                                "voting" => "Voting", "ready" => "Map selected", _ => "Waiting",
                            }));
                        }).response;
                        if ui.interact(response.rect, ui.scope_id().with(&lobby.id), egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.selected = Some(lobby.id.clone());
                            self.build.clone_from(&lobby.build);
                            self.mode.clone_from(&lobby.mode);
                            self.map.clone_from(&lobby.map);
                            self.capacity = lobby.capacity;
                            self.feedback = None;
                        }
                        ui.add_space(8.0);
                    }
                });
            });
            ui.add_space(8.0);
            ui.vertical(|ui| { egui::ScrollArea::vertical().id_salt("match-details").show(ui, |ui| self.details(ui, admin)); });
        });
        None
    }

    fn live(&mut self, ui: &mut egui::Ui, admin: &Admin, sessions: &[(String, u64)], discord: &HashMap<String, String>) -> Option<Pick> {
        if self.snapshot.running.is_empty() { ui.weak("No match is running."); return None; }
        if let Err(error) = &self.boards {
            ui.colored_label(Color32::from_rgb(240, 190, 90), format!("No live scoreboards, the server may need an update ({error})."));
        }
        ui.checkbox(&mut self.together, "All players in one list").on_hover_text("Compares the players of every match.");
        ui.add_space(8.0);
        let mut pick = None;
        let boards = || self.boards.iter().flatten().chain(&self.worker_boards);
        egui::ScrollArea::both().id_salt("live-matches").auto_shrink([false, false]).show(ui, |ui| {
            if self.together {
                pick = scoreboard::table(ui, "all-players", boards().flat_map(|board| &board.players).filter(|player| !player.bot), &mut self.sort, discord);
                return;
            }
            for active in &self.snapshot.running {
                let catalog = self.snapshot.catalogs.iter().find(|c| c.build == active.build).expect("active match catalog");
                let map = &catalog.maps.iter().find(|m| m.key == active.map).expect("active match map").name;
                let mode = &catalog.modes.iter().find(|m| m.key == active.mode).expect("active match mode").name;
                let present = active.players.iter().filter(|p| !matches!(p.state.as_str(), "left" | "failed")).count();
                let board = boards().find(|board| board.id == active.id);
                let place = if active.host.is_some() { "[P2P]" } else { active.region.as_deref().unwrap_or("[Dedicated]") };
                let progress = board.map_or_else(|| active.state.clone(), |board| if board.state == "InGame" {
                    format!("{} : {}  ·  {} left", board.scores[0], board.scores[1], crate::app::minutes_seconds(board.seconds_left))
                } else { crate::app::words(&board.state) });
                egui::CollapsingHeader::new(format!("{mode}  ·  {map}  ·  {progress}  ·  {present}/{} players  ·  {place}  ·  {}", active.capacity, catalog.label()))
                    .id_salt(&active.id).default_open(self.snapshot.running.len() <= 3).show(ui, |ui| {
                    match board {
                        Some(board) => for (team, label) in [("alpha", "Alpha"), ("bravo", "Bravo")] {
                            ui.strong(label);
                            let players = board.players.iter().filter(|player| player.team.as_deref() == Some(team));
                            pick = scoreboard::table(ui, (&active.id, team), players, &mut self.sort, discord).or(pick.take());
                            ui.add_space(8.0);
                        },
                        None => for player in &active.players {
                            let host = if active.host.as_deref() == Some(player.profile.as_str()) { " (Host)" } else { "" };
                            ui.label(format!("{}  ·  {}{host}  ·  {}", if player.team == 0 { "Alpha" } else { "Bravo" }, player.name, player.state));
                        },
                    }
                    let session = sessions.iter().find(|(profile, _)| active.players.iter().any(|player| &player.profile == profile))
                        .map(|&(_, session)| session);
                    ui.horizontal(|ui| {
                        self.live_recordings.watch_match(ui, &active.id);
                        ui.add_enabled_ui(session.is_some(), |ui| {
                            ui.label("Time left");
                            crate::app::time_left_field(ui, &mut self.time_left);
                            if ui.button("Set").on_hover_text("Available once the match is running.").clicked()
                                && let Some(session) = session {
                                admin.send(Purpose::Action(format!("Set the match's time left to {}", crate::app::minutes_seconds(self.time_left))),
                                    &format!("timeleft {session} {}", self.time_left));
                            }
                            if ui.button("End match").on_hover_text("Ends the match now: results, then everyone returns to the main menu.").clicked()
                                && let Some(session) = session {
                                admin.send(Purpose::Action("Ended the match".to_owned()), &format!("timeleft {session} 1"));
                            }
                        });
                        if ui.add_enabled(!self.action, egui::Button::new("Return players to menu")).clicked() {
                            self.action = true;
                            admin.send_proxy(Purpose::MatchAction, &format!("match-stop {}", active.id));
                        }
                    });
                });
            }
        });
        pick
    }

    fn details(&mut self, ui: &mut egui::Ui, admin: &Admin) {
        if self.snapshot.catalogs.is_empty() { return; }
        if self.build.is_empty() { self.build.clone_from(&self.snapshot.catalogs[0].build); }
        let catalog = self.snapshot.catalogs.iter().find(|catalog| catalog.build == self.build).expect("selected catalog");
        if !catalog.modes.iter().any(|mode| mode.key == self.mode) { self.mode.clone_from(&catalog.modes[0].key); }
        let selected = self.selected.as_ref().and_then(|id| self.snapshot.lobbies.iter().find(|lobby| &lobby.id == id));
        ui.horizontal(|ui| {
            ui.strong(if selected.is_some() { "Lobby settings" } else { "Create lobby" });
            if let Some(lobby) = selected {
                ui.add_space(8.0);
                ui.colored_label(if lobby.ready { Color32::LIGHT_GREEN } else { Color32::from_rgb(220, 180, 70) },
                    match lobby.state.as_str() {
                        "voting" => format!("Voting · {} s", lobby.remaining_ms.div_ceil(1000)),
                        "ready" => "Map selected".to_owned(),
                        _ => format!("Waiting · {} / {} minimum", lobby.players.len(), lobby.minimum_players),
                    })
                    .on_hover_text(&lobby.id);
            }
        });
        ui.add_space(8.0);
        egui::Frame::group(ui.style()).inner_margin(16.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add_enabled_ui(!self.action, |ui| {
                egui::Grid::new("match-settings").num_columns(2).spacing([24.0, 12.0]).show(ui, |ui| {
                    ui.label("Season");
                    ui.add_enabled_ui(selected.is_none(), |ui| {
                        egui::ComboBox::from_id_salt("match-build").width(220.0).selected_text(catalog.label()).show_ui(ui, |ui| {
                            for catalog in &self.snapshot.catalogs {
                                ui.selectable_value(&mut self.build, catalog.build.clone(), catalog.label());
                            }
                        });
                    });
                    ui.end_row();
                    let catalog = self.snapshot.catalogs.iter().find(|catalog| catalog.build == self.build).expect("selected catalog");
                    if !catalog.modes.iter().any(|mode| mode.key == self.mode) { self.mode.clone_from(&catalog.modes[0].key); }
                    let mode = catalog.modes.iter().find(|mode| mode.key == self.mode).expect("selected mode");
                    ui.label("Game mode");
                    egui::ComboBox::from_id_salt("match-mode").width(220.0).selected_text(&mode.name).show_ui(ui, |ui| {
                        for mode in &catalog.modes {
                            let maps = catalog.maps.iter().filter(|map| map.playable.contains(&mode.key)).count();
                            ui.selectable_value(&mut self.mode, mode.key.clone(), format!("{} · {maps} maps", mode.name));
                        }
                    });
                    ui.end_row();
                    let maps: Vec<_> = catalog.maps.iter().filter(|map| map.modes.contains(&self.mode)).collect();
                    if !maps.iter().any(|map| map.key == self.map) { self.map.clone_from(&maps[0].key); }
                    let map = maps.iter().find(|map| map.key == self.map).expect("selected map");
                    let mode_key = self.mode.clone();
                    let name = |map: &Map| if map.playable.contains(&mode_key) { map.name.clone() } else { format!("{} · no data", map.name) };
                    ui.label("Map");
                    egui::ComboBox::from_id_salt("match-map").width(220.0).selected_text(name(map)).show_ui(ui, |ui| {
                        for map in &maps { ui.selectable_value(&mut self.map, map.key.clone(), name(map)); }
                    });
                    ui.end_row();
                    ui.label("Player limit");
                    egui::ComboBox::from_id_salt("match-capacity").width(220.0).selected_text(self.capacity.to_string()).show_ui(ui, |ui| {
                        for capacity in [2, 4, 6, 8, 10, 12, 16, 20, 24] { ui.selectable_value(&mut self.capacity, capacity, capacity.to_string()); }
                    });
                    ui.end_row();
                });
                ui.add_space(16.0);
                let enough = selected.is_none_or(|lobby| self.capacity as usize >= lobby.players.len());
                let label = if selected.is_some() { "Apply changes" } else { "Create lobby" };
                if ui.add_enabled(enough, egui::Button::new(label)).clicked() {
                    let command = if let Some(id) = &self.selected {
                        format!("match-plan {id} {} {} {}", self.mode, self.map, self.capacity)
                    } else { format!("match-create {} {} {} {}", self.build, self.mode, self.map, self.capacity) };
                    self.action = true;
                    admin.send_proxy(Purpose::MatchAction, &command);
                }
                if !enough { ui.colored_label(Color32::LIGHT_RED, "The limit must include all current players."); }
            });
        });
        ui.add_space(16.0);
        if let Some(lobby) = selected {
            ui.horizontal(|ui| {
                ui.strong("Map vote");
                match lobby.state.as_str() {
                    "voting" => { ui.label(format!("{} s remaining", lobby.remaining_ms.div_ceil(1000))); }
                    "ready" => { ui.colored_label(Color32::LIGHT_GREEN, "Map selected"); }
                    _ => { ui.weak(format!("Starts at {} players", lobby.minimum_players)); }
                }
            });
            ui.add_space(8.0);
            egui::Frame::group(ui.style()).inner_margin(12.0).show(ui, |ui| {
                for (index, candidate) in lobby.candidates.iter().enumerate() {
                    let label = if candidate.random { "Random map".to_owned() } else {
                        let map = &catalog.maps.iter().find(|m| Some(&m.key) == candidate.map.as_ref()).expect("ballot map").name;
                        let mode = &catalog.modes.iter().find(|m| Some(&m.key) == candidate.mode.as_ref()).expect("ballot mode").name;
                        format!("{map} · {mode}")
                    };
                    ui.horizontal(|ui| {
                        if lobby.winner == Some(index) { ui.colored_label(Color32::LIGHT_GREEN, "Selected"); }
                        ui.label(label);
                        ui.weak(format!("{} votes", candidate.votes));
                        if lobby.state == "voting" && ui.add_enabled(!self.action, egui::Button::new("Choose")).clicked() {
                            self.action = true;
                            admin.send_proxy(Purpose::MatchAction, &format!("match-winner {} {index}", lobby.id));
                        }
                    });
                }
                ui.add_space(8.0);
                let label = if lobby.state == "voting" { "Finish voting" } else { "Start voting" };
                let enabled = !self.action && !lobby.players.is_empty() && lobby.state != "ready";
                if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                    self.action = true;
                    let verb = if lobby.state == "voting" { "match-winner" } else { "match-voting" };
                    admin.send_proxy(Purpose::MatchAction, &format!("{verb} {}", lobby.id));
                }
            });
        }
        ui.add_space(16.0);
        if let Some(lobby) = selected {
            ui.horizontal(|ui| {
                ui.strong("Players");
                ui.weak(format!("{} / {}", lobby.players.len(), lobby.capacity));
            });
            ui.add_space(8.0);
            egui::Frame::group(ui.style()).inner_margin(12.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                if lobby.players.is_empty() { ui.weak("Waiting for players"); }
                for player in &lobby.players { ui.label(&player.name).on_hover_text(&player.profile); }
            });
            ui.add_space(16.0);
            ui.horizontal(|ui| {
                let start = ui.add_enabled(!self.action && lobby.start_error.is_none(), egui::Button::new("Start match"))
                    .on_hover_text("Starts the selected map with the current players, including a solo host test.");
                if start.clicked() {
                    self.action = true;
                    admin.send_proxy(Purpose::MatchAction, &format!("match-start {} force", lobby.id));
                }
                if ui.add_enabled(!self.action, egui::Button::new("Cancel lobby")).clicked() {
                    self.action = true;
                    admin.send_proxy(Purpose::MatchAction, &format!("match-cancel {}", lobby.id));
                }
            });
            if let Some(reason) = &lobby.start_error { ui.weak(reason); }
        }
    }
}

impl Catalog {
    pub(crate) fn label(&self) -> String {
        self.name.strip_prefix("season").map_or_else(|| self.name.clone(), |number| format!("Season {number}"))
    }
}
