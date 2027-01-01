//! BattleCat server controls and developer tools.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use serde_json::Value;

use crate::admin::{Admin, Purpose};
use crate::data::{self, Build, Content};
use crate::datapacks::{self, Job, Release, Releases};
use crate::services::{Services, State};
use crate::settings::{AuthMode, Form, LOG_LEVELS, Line, Settings};

const POLL: Duration = Duration::from_secs(1);
const RECORDS: usize = 20_000;
const CONSOLE_LINES: usize = 1000;
const ACTIVITY: usize = 50;
const FIELD_KINDS: [&str; 12] = ["id", "guid", "u", "i", "u16", "u64", "i64", "f", "v", "b", "s", "hex"];
const REFILL_HELP: &str = "Fills magazines (except during a reload), reserve ammunition and the grenade. The ability and the ultimate stay as they are.";
pub(crate) const GREEN: Color32 = Color32::from_rgb(90, 190, 110);
const YELLOW: Color32 = Color32::from_rgb(220, 180, 70);
pub(crate) const RED: Color32 = Color32::from_rgb(220, 90, 80);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Matches,
    Workers,
    Sessions,
    Players,
    Rewards,
    Settings,
    DataPacks,
    Developer,
    Advanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionFilter {
    All,
    Match,
    Practice,
    Menu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PlayerFilter {
    All,
    Online,
    Banned,
    ChatBanned,
    Flagged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlaggedSort {
    Kd,
    Flags,
    Recent,
    Name,
}

/// A season's data pack as the Data packs page shows it.
struct PackView {
    /// The installed pack's version and whether its files are still as installed.
    installed: Option<(u32, bool)>,
    job: Option<Arc<Mutex<Job>>>,
    error: Option<String>,
}

fn installed_pack(data: &Path, folder: &str, build: &Build) -> Option<(u32, bool)> {
    datapacks::installed(data, folder, &build.app_build_id).map(|(pack, intact)| (pack.version, intact))
}

fn pack_views(server: &Path, builds: &BTreeMap<String, Build>) -> BTreeMap<String, PackView> {
    let data = data::folder(server);
    builds.iter().map(|(folder, build)| (folder.clone(), PackView { installed: installed_pack(&data, folder, build), job: None, error: None })).collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SettingsTab {
    General,
    Advanced,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Console,
    Events,
    Packets,
    Output,
    File,
}

struct Session {
    id: u64,
    build: String,
    player: Option<String>,
    profile: String,
    world: String,
    practice: bool,
    /// The world instance; players of one match share it.
    instance: u64,
    connected: u64,
}

/// A player on an extension VPS worker.
#[derive(serde::Deserialize)]
struct WorkerSession {
    profile: String,
    world: String,
    server: String,
}

struct Record {
    time: String,
    event: String,
    conn: Option<u64>,
    summary: String,
    /// Lowercase event, summary and JSON, for the filter.
    text: String,
    value: Value,
}

enum ConsoleLine {
    Command(String),
    Answer(String),
    Error(String),
}

#[derive(Default)]
struct RemoteLive {
    polled: bool,
    loaded_max: bool,
    active: u64,
    queued: u64,
    limit_enabled: bool,
    max_players: u32,
    loaded_bypass: bool,
    bypass_roles: String,
    loaded_hosting: bool,
    dedicated: bool,
    p2p: bool,
    dedicated_available: bool,
    p2p_available: bool,
    loaded_xp_events: bool,
    double_weapon_xp: bool,
    double_player_xp: bool,
    double_character_xp: bool,
    loaded_unlocks: bool,
    unlock_categories: Vec<String>,
    unlocked: std::collections::BTreeSet<String>,
    loaded_matchmaking: bool,
    voting_seconds: u32,
    player_wait_seconds: u32,
    bots_enabled: bool,
    matchmaking_locked: bool,
    last_error: Option<String>,
}

pub struct App {
    matches: crate::matches::Matches,
    rewards: crate::rewards::Editor,
    server: PathBuf,
    admin: Admin,
    services: Services,
    builds: BTreeMap<String, Build>,
    packs: BTreeMap<String, PackView>,
    /// The data repository and its newest releases, looked up at start and on request.
    repository: Result<String, String>,
    releases: Option<Arc<Mutex<Option<Releases>>>>,
    content: Content,
    page: Page,
    tool: Tool,
    settings_tab: SettingsTab,

    status: Option<Value>,
    sessions: Vec<Session>,
    /// Sessions seen in the previous poll; None before the first one.
    known: Option<HashSet<u64>>,
    /// Player names and builds of sessions, also after they ended.
    names: HashMap<u64, String>,
    session_builds: HashMap<u64, String>,
    selected: Option<u64>,
    state: Option<Value>,
    states: HashMap<u64, Value>,
    polled: Option<Instant>,
    polls: usize,
    restart: bool,
    activity: VecDeque<(String, String)>,
    feedback: Option<(bool, String)>,

    health: i32,
    /// Time left to set for a Practice session or match, in seconds.
    time_left: u32,
    /// Alpha and Bravo.
    scores: [i32; 2],
    disconnect: Option<u64>,

    /// Backend players, the one shown and its store item categories.
    players: Result<Vec<Value>, String>,
    player: Option<String>,
    summary: Vec<Value>,
    /// The chosen player's flagged matches.
    flags: Vec<Value>,
    /// The selected player's chat messages, as the proxy answered.
    chat: Result<Value, String>,
    players_polled: Option<Instant>,
    player_search: String,
    player_recordings: crate::recordings::Recordings,
    player_filter: PlayerFilter,
    flagged_sort: FlaggedSort,
    /// Session list search, category filter, and match-instance grouping.
    session_search: String,
    session_filter: SessionFilter,
    session_grouped: bool,
    /// Proxy ExtensionHub snapshot for regional VPS workers.
    extensions: Option<Result<Value, String>>,
    extensions_polled: Option<Instant>,
    /// Draft live player cap text per worker ID (0 = unlimited).
    worker_limits: std::collections::HashMap<String, String>,
    /// The players on extension VPS workers.
    worker_sessions: Vec<WorkerSession>,
    /// "reset" or "delete" of the shown player, awaiting confirmation.
    confirm_player: Option<&'static str>,
    /// Categories waiting for the host to confirm unlocking them for every player.
    confirm_everyone: Vec<String>,

    settings: Result<Settings, String>,
    form: Result<Form, String>,
    saved_form: Option<Form>,
    settings_note: String,
    show_discord_secret: bool,
    remote_host: Option<String>,
    remote_live: RemoteLive,

    console: VecDeque<ConsoleLine>,
    input: String,
    history: Vec<String>,
    history_at: Option<usize>,
    target: String,
    event: String,
    fields: Vec<(usize, String)>,
    raw: String,
    records: VecDeque<Record>,
    paused: bool,
    filter: String,
    show_client: bool,
    show_server: bool,
    show_other: bool,
    record: Option<usize>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, server: PathBuf) -> Result<Self, String> {
        let data = data::folder(&server);
        let builds = data::builds(&data)?;
        let content = data::content(&data)?;
        let packs = pack_views(&server, &builds);
        let repository = datapacks::repository(&data);
        let releases = repository.as_ref().ok().map(|repository| datapacks::check(repository.clone(), cc.egui_ctx.clone()));
        let mut app = Self {
            matches: crate::matches::Matches::default(),
            rewards: crate::rewards::Editor::default(),
            admin: Admin::start(&cc.egui_ctx)?,
            services: Services::new(),
            builds,
            packs,
            repository,
            releases,
            content,
            server,
            page: Page::Overview,
            tool: Tool::Console,
            settings_tab: SettingsTab::General,
            status: None,
            sessions: Vec::new(),
            known: None,
            names: HashMap::new(),
            session_builds: HashMap::new(),
            selected: None,
            state: None,
            states: HashMap::new(),
            polled: None,
            polls: 0,
            restart: false,
            activity: VecDeque::new(),
            feedback: None,
            health: 100,
            time_left: 3600,
            scores: [0; 2],
            disconnect: None,
            players: Ok(Vec::new()),
            player: None,
            summary: Vec::new(),
            flags: Vec::new(),
            chat: Ok(Value::Null),
            players_polled: None,
            player_search: String::new(),
            player_recordings: Default::default(),
            player_filter: PlayerFilter::All,
            flagged_sort: FlaggedSort::Kd,
            session_search: String::new(),
            session_filter: SessionFilter::All,
            session_grouped: true,
            extensions: None,
            extensions_polled: None,
            worker_limits: std::collections::HashMap::new(),
            worker_sessions: Vec::new(),
            confirm_player: None,
            confirm_everyone: Vec::new(),
            settings: Err(String::new()),
            form: Err(String::new()),
            saved_form: None,
            settings_note: String::new(),
            show_discord_secret: false,
            remote_host: std::env::var("BATTLECAT_SSH").ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()),
            remote_live: RemoteLive::default(),
            console: VecDeque::new(),
            input: String::new(),
            history: Vec::new(),
            history_at: None,
            target: String::new(),
            event: "healthSnapshot".into(),
            fields: Vec::new(),
            raw: String::new(),
            records: VecDeque::new(),
            paused: false,
            filter: String::new(),
            show_client: true,
            show_server: true,
            show_other: true,
            record: None,
        };
        app.load_settings();
        Ok(app)
    }

    fn load_settings(&mut self) {
        self.settings = Settings::load(&self.server);
        self.form = self.settings.as_ref().map_err(Clone::clone).and_then(|settings| Form::read(settings, &self.builds, &self.content.store));
        self.saved_form = self.form.as_ref().ok().cloned();
    }

    /// Allowed seasons the services leave out because their data pack is missing or changed.
    fn unserved_seasons(&self) -> Vec<String> {
        let allowed = |build: &str| self.form.as_ref().map_or(true, |form| form.seasons.get(build).copied().unwrap_or(false));
        self.packs.iter().rev().filter(|(build, view)| allowed(build) && !view.installed.is_some_and(|(_, intact)| intact))
            .map(|(build, _)| self.season(build)).collect()
    }

    /// Seasons whose installed pack is older than the newest release.
    fn pack_updates(&self) -> Vec<String> {
        self.packs.iter().rev().filter(|(build, view)| view.installed.is_some_and(|(version, intact)| intact
            && self.release(build).is_some_and(|release| release.version > version))).map(|(build, _)| self.season(build)).collect()
    }

    /// The newest release of the build folder's client build, once the check has answered.
    fn release(&self, folder: &str) -> Option<Release> {
        let build = &self.builds.get(folder)?.app_build_id;
        let releases = self.releases.as_ref()?.lock().expect("release check");
        releases.as_ref()?.as_ref().ok()?.get(build).cloned()
    }

    fn install_pack(&mut self, folder: &str, release: Release, ctx: &egui::Context) {
        let target = datapacks::Target { data: data::folder(&self.server), folder: folder.to_owned(),
            build: self.builds[folder].app_build_id.clone(), repository: self.repository.clone().expect("a release names its repository") };
        let view = self.packs.get_mut(folder).expect("listed build");
        view.error = None;
        view.job = Some(datapacks::install(target, release, ctx.clone()));
    }

    fn finish_installs(&mut self) {
        let data = data::folder(&self.server);
        let mut installed = Vec::new();
        for (build, view) in &mut self.packs {
            let Some(result) = view.job.as_ref().and_then(|job| job.lock().expect("pack job").result.take()) else { continue };
            view.job = None;
            view.installed = installed_pack(&data, build, &self.builds[build]);
            match result {
                Ok(version) => installed.push((build.clone(), version)),
                Err(error) => view.error = Some(error),
            }
        }
        for (build, version) in installed {
            let restart = if self.services.running() { "; restart the server to serve it" } else { "" };
            self.log(format!("{} data pack {version} installed{restart}", self.season(&build)));
        }
    }

    fn data_packs_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Data packs");
        ui.add_space(4.0);
        ui.label("Each season needs its data pack, map data baked from the game files. The server serves a season only once its pack is installed; restart it after installing.");
        ui.add_space(8.0);
        let checking = self.releases.as_ref().is_some_and(|releases| releases.lock().expect("release check").is_none());
        let failure = match &self.repository {
            Err(error) => Some(error.clone()),
            Ok(_) => self.releases.as_ref().and_then(|releases| releases.lock().expect("release check").as_ref()
                .and_then(|found| found.as_ref().err().cloned())),
        };
        let mut install = None;
        card(ui, |ui| {
            egui::Grid::new("packs").num_columns(4).spacing([24.0, 10.0]).show(ui, |ui| {
                for heading in ["Season", "Installed", "Published", ""] {
                    ui.label(RichText::new(heading).strong());
                }
                ui.end_row();
                for (build, view) in self.packs.iter().rev() {
                    ui.label(self.season(build));
                    match view.installed {
                        None => { ui.label("-"); }
                        Some((0, true)) => { ui.colored_label(GREEN, "Local data"); }
                        Some((version, true)) => { ui.colored_label(GREEN, format!("Version {version}")); }
                        Some((0, false)) => { ui.colored_label(RED, "Local data, changed"); }
                        Some((version, false)) => { ui.colored_label(RED, format!("Version {version}, changed")); }
                    }
                    let release = self.release(build);
                    ui.label(match &release {
                        Some(release) => format!("Version {}", release.version),
                        None if checking => "Checking...".into(),
                        None => "-".into(),
                    });
                    if let Some(job) = &view.job {
                        let job = job.lock().expect("pack job");
                        let fraction = job.received as f32 / job.total.max(1) as f32;
                        ui.add(egui::ProgressBar::new(fraction).desired_width(200.0).text(format!("{:.1} MB", job.received as f64 / 1_000_000.0)));
                    } else if let Some(release) = release.filter(|release| view.installed.is_none_or(|(version, intact)| !intact || version < release.version)) {
                        ui.horizontal(|ui| {
                            let action = match view.installed {
                                None => "Install",
                                Some((_, false)) => "Repair",
                                Some(_) => "Update",
                            };
                            if ui.button(action).clicked() { install = Some((build.clone(), release)); }
                            if let Some(error) = &view.error { ui.colored_label(RED, error.as_str()); }
                        });
                    } else if view.installed.is_some_and(|(_, intact)| intact) {
                        ui.colored_label(GREEN, "Up to date");
                    } else {
                        ui.colored_label(YELLOW, "No published pack");
                    }
                    ui.end_row();
                }
            });
        });
        let mut check = false;
        ui.horizontal(|ui| {
            check = ui.add_enabled(!checking && self.repository.is_ok(), egui::Button::new("Check for updates")).clicked();
            if let Some(error) = &failure { ui.colored_label(RED, error.as_str()); }
        });
        if check {
            self.releases = Some(datapacks::check(self.repository.clone().expect("checked repository"), ui.ctx().clone()));
        }
        if self.services.running() && ui.button("Restart server").clicked() {
            self.services.stop();
            self.restart = true;
            self.log("Server restarting".into());
        }
        if let Some((build, release)) = install { self.install_pack(&build, release, ui.ctx()); }
    }

    fn season(&self, build: &str) -> String {
        self.builds.get(build).map_or_else(|| build.to_owned(), |build| build.season.clone())
    }

    fn player_name(&self, id: u64) -> String {
        self.names.get(&id).cloned().unwrap_or_else(|| format!("Player {id}"))
    }

    fn log(&mut self, text: String) {
        if self.activity.len() == ACTIVITY {
            self.activity.pop_back();
        }
        self.activity.push_front((clock(), text));
    }

    fn act(&mut self, command: String, description: String) {
        self.feedback = None;
        self.admin.send(Purpose::Action(description), &command);
    }

    fn run_console(&mut self, command: String) {
        self.push_console(ConsoleLine::Command(command.clone()));
        self.admin.send(Purpose::Console, &command);
    }

    fn push_console(&mut self, line: ConsoleLine) {
        if self.console.len() == CONSOLE_LINES {
            self.console.pop_front();
        }
        self.console.push_back(line);
    }

    fn running(&self) -> bool {
        self.status.is_some()
    }

    fn start(&mut self, ctx: &egui::Context) {
        match self.services.start(&self.server, ctx) {
            Ok(()) => self.log("Server starting".into()),
            Err(error) => self.services.state = State::Exited(error),
        }
    }

    fn poll(&mut self) {
        if self.page == Page::Matches { self.matches.poll(&self.admin); }
        if matches!(self.page, Page::Workers | Page::Overview) && self.extensions_polled.is_none_or(|polled| polled.elapsed() >= POLL) {
            self.extensions_polled = Some(Instant::now());
            self.admin.send_proxy(Purpose::Extensions, "extensions");
        }
        if self.page == Page::Rewards { self.rewards.poll(&self.admin); }
        if matches!(self.page, Page::Players | Page::Matches) && self.players_polled.is_none_or(|polled| polled.elapsed() >= POLL) {
            self.players_polled = Some(Instant::now());
            self.admin.send_backend(Purpose::Players, "players");
            if let Some(id) = &self.player {
                self.admin.send_backend(Purpose::Summary(id.clone()), &format!("summary {id}"));
                self.admin.send_backend(Purpose::Flags(id.clone()), &format!("flags {id}"));
                self.admin.send_proxy(Purpose::Chat(id.clone()), &format!("chat-log {id}"));
            }
        }
        if self.page == Page::Players && let Some(id) = &self.player { self.player_recordings.poll(&self.admin, &format!("recordings {id}")); }
        if self.polls != 0 || self.polled.is_some_and(|polled| polled.elapsed() < POLL) {
            return;
        }
        self.polled = Some(Instant::now());
        self.admin.send(Purpose::Status, "status");
        self.admin.send(Purpose::Sessions, "sessions");
        self.admin.send_proxy(Purpose::WorkerSessions, "extension-sessions");
        self.polls = 2;
        if let Some(id) = self.selected {
            self.admin.send(Purpose::State(id), &format!("state {id}"));
            self.polls += 1;
        }
        if self.page == Page::Players && let Some(profile) = &self.player {
            for session in self.sessions.iter().filter(|session| &session.profile == profile && session.world != "menu"
                && self.selected != Some(session.id)) {
                self.admin.send(Purpose::State(session.id), &format!("state {}", session.id));
                self.polls += 1;
            }
        }
    }

    fn receive(&mut self) {
        let answers: Vec<_> = self.admin.answers().collect();
        for answer in answers {
            match answer.purpose {
                Purpose::Matches => self.matches.receive(answer.result, false),
                Purpose::Scoreboards => self.matches.receive_scoreboards(answer.result),
                Purpose::WorkerScoreboards => self.matches.receive_worker_scoreboards(answer.result),
                Purpose::MatchAction => self.matches.receive(answer.result, true),
                Purpose::PlaylistAction => {
                    if self.matches.playlists.saved(answer.result) { self.admin.send(Purpose::PlaylistSync, "playlist-sync"); }
                }
                Purpose::PlaylistSync => self.matches.playlists.synced(answer.result),
                Purpose::RewardsItems => self.rewards.receive_items(answer.result),
                Purpose::RewardsTrack => self.rewards.receive(answer.result, false),
                Purpose::RewardsSave => self.rewards.receive(answer.result, true),
                Purpose::Status => {
                    self.polls -= 1;
                    let was_running = self.running();
                    self.status = answer.result.ok();
                    if was_running != self.running() {
                        self.log(if self.running() { "Server is running" } else { "Server stopped" }.into());
                    }
                }
                Purpose::Sessions => {
                    self.polls -= 1;
                    let list = answer.result.ok().and_then(|value| value.as_array().cloned()).unwrap_or_default();
                    self.update_sessions(&list);
                }
                Purpose::State(id) => {
                    self.polls -= 1;
                    match &answer.result {
                        Ok(value) => { self.states.insert(id, value.clone()); }
                        Err(_) => { self.states.remove(&id); }
                    }
                    if self.selected == Some(id) {
                        self.state = answer.result.ok();
                    }
                }
                Purpose::Action(description) => match answer.result {
                    Ok(_) => {
                        self.feedback = Some((true, format!("{description}.")));
                        self.log(description);
                        self.polled = None;
                    }
                    Err(error) => self.feedback = Some((false, format!("{description} failed: {error}"))),
                },
                Purpose::Players => {
                    self.players = answer.result.map(|value| value.as_array().cloned().unwrap_or_default());
                }
                // Older servers do not know the command.
                Purpose::Flags(id) => if self.player.as_ref() == Some(&id) {
                    self.flags = answer.result.ok().and_then(|value| value.as_array().cloned()).unwrap_or_default();
                },
                Purpose::Chat(id) => if self.player.as_ref() == Some(&id) { self.chat = answer.result; },
                Purpose::Summary(id) => {
                    if self.player.as_ref() == Some(&id) {
                        self.summary = answer.result.ok().and_then(|value| value.as_array().cloned()).unwrap_or_default();
                    }
                }
                Purpose::Inventory(description) => {
                    match answer.result {
                        Ok(_) if description.is_empty() => {}
                        Ok(_) => {
                            self.feedback = Some((true, format!("{description}.")));
                            self.log(description);
                        }
                        Err(error) => self.feedback = Some((false, format!("Changing the inventory failed: {error}"))),
                    }
                    self.players_polled = None;
                }
                Purpose::Console => {
                    let line = match answer.result {
                        Ok(value) => ConsoleLine::Answer(serde_json::to_string_pretty(&value).expect("JSON")),
                        Err(error) => ConsoleLine::Error(error),
                    };
                    self.push_console(line);
                }
                Purpose::RemoteMaxPlayers => match answer.result {
                    Ok(v) => {
                        let max = v["maxPlayers"].as_i64().unwrap_or(-1);
                        self.remote_live.active = v["active"].as_u64().unwrap_or(0);
                        self.remote_live.queued = v["queueLength"].as_u64().unwrap_or(0);
                        self.remote_live.limit_enabled = max >= 0;
                        self.remote_live.max_players = max.max(0) as u32;
                        self.remote_live.loaded_max = true;
                        self.remote_live.last_error = None;
                    }
                    Err(e) => self.remote_live.last_error = Some(format!("max-players: {e}")),
                },
                Purpose::RemoteBypassRoles => match answer.result {
                    Ok(v) => {
                        let roles: Vec<&str> = v["roleIds"].as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                            .unwrap_or_default();
                        self.remote_live.bypass_roles = roles.join(", ");
                        self.remote_live.loaded_bypass = true;
                        self.remote_live.last_error = None;
                    }
                    Err(e) => self.remote_live.last_error = Some(format!("queue-bypass-roles: {e}")),
                },
                Purpose::RemoteHostingModes => match answer.result {
                    Ok(v) => {
                        self.remote_live.dedicated = v["dedicated"].as_bool().unwrap_or(true);
                        self.remote_live.p2p = v["p2p"].as_bool().unwrap_or(false);
                        self.remote_live.dedicated_available = v["dedicatedAvailable"].as_bool().unwrap_or(self.remote_live.dedicated);
                        self.remote_live.p2p_available = v["p2pAvailable"].as_bool().unwrap_or(self.remote_live.p2p);
                        self.remote_live.loaded_hosting = true;
                        self.remote_live.last_error = None;
                    }
                    Err(e) => self.remote_live.last_error = Some(format!("hosting-modes: {e}")),
                },
                Purpose::RemoteXpEvents => match answer.result {
                    Ok(v) => {
                        self.remote_live.double_weapon_xp = v["weapon"].as_bool().unwrap_or(false);
                        self.remote_live.double_player_xp = v["player"].as_bool().unwrap_or(false);
                        self.remote_live.double_character_xp = v["character"].as_bool().unwrap_or(false);
                        self.remote_live.loaded_xp_events = true;
                        self.remote_live.last_error = None;
                    }
                    Err(e) => self.remote_live.last_error = Some(format!("xp-events: {e}")),
                },
                Purpose::RemoteUnlocks => match answer.result {
                    Ok(v) => {
                        self.remote_live.unlock_categories = v["categories"].as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default();
                        self.remote_live.unlocked = v["unlocks"].as_array()
                            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                            .unwrap_or_default();
                        self.remote_live.loaded_unlocks = true;
                        self.remote_live.last_error = None;
                    }
                    Err(e) => self.remote_live.last_error = Some(format!("unlocks: {e}")),
                },
                Purpose::RemoteMatchmaking => match answer.result {
                    Ok(v) => {
                        self.remote_live.voting_seconds = v["votingSeconds"].as_u64().unwrap_or(25) as u32;
                        self.remote_live.player_wait_seconds = v["playerWaitSeconds"].as_u64().unwrap_or(30) as u32;
                        self.remote_live.bots_enabled = v["bots"].as_bool().unwrap_or(true);
                        self.remote_live.matchmaking_locked = v["locked"].as_bool().unwrap_or(false);
                        self.remote_live.loaded_matchmaking = true;
                        self.remote_live.last_error = None;
                    }
                    Err(e) => self.remote_live.last_error = Some(format!("matchmaking-settings: {e}")),
                },
                Purpose::Recordings(command) => {
                    self.matches.receive_recordings(&command, &answer.result);
                    self.player_recordings.receive(&command, &answer.result);
                }
                Purpose::Extensions => {
                    self.extensions = Some(answer.result);
                }
                // Older servers do not know the command.
                Purpose::WorkerSessions => {
                    self.worker_sessions = answer.result.ok().and_then(|list| serde_json::from_value(list).ok()).unwrap_or_default();
                }
            }
        }
        let records: Vec<_> = self.admin.records().collect();
        for value in records {
            if !self.paused {
                self.add_record(value);
            }
        }
    }

    fn update_sessions(&mut self, list: &[Value]) {
        self.sessions = list.iter().filter_map(|session| Some(Session {
            id: session["id"].as_u64()?,
            build: session["build"].as_str()?.to_owned(),
            player: session["player"]["name"].as_str().map(str::to_owned),
            profile: session["player"]["profile"].as_str()?.to_owned(),
            world: session["world"].as_str()?.to_owned(),
            practice: session["world"].as_str()? == "practice",
            instance: session["instance"].as_u64()?,
            connected: session["connectedSeconds"].as_u64()?,
        })).collect();
        let current: HashSet<u64> = self.sessions.iter().map(|session| session.id).collect();
        self.states.retain(|id, _| current.contains(id));
        let mut joined = Vec::new();
        for session in &self.sessions {
            if let Some(name) = &session.player {
                self.names.insert(session.id, name.clone());
            }
            self.session_builds.insert(session.id, session.build.clone());
            if self.known.as_ref().is_some_and(|known| !known.contains(&session.id)) {
                joined.push(format!("{} joined {} ({})", self.player_name(session.id),
                    world_name(&session.world), self.season(&session.build)));
            }
        }
        let left: Vec<u64> = self.known.iter().flatten().filter(|id| !current.contains(id)).copied().collect();
        for text in joined {
            self.log(text);
        }
        for id in left {
            let text = format!("{} left", self.player_name(id));
            self.log(text);
        }
        if self.selected.is_some_and(|id| !current.contains(&id)) {
            self.state = None;
        }
        self.known = Some(current);
    }

    fn add_record(&mut self, value: Value) {
        let event = value["event"].as_str().unwrap_or("?").to_owned();
        let conn = value["conn"].as_u64();
        if let ("connected", Some(conn), Some(build)) = (event.as_str(), conn, value["build"].as_str()) {
            self.session_builds.insert(conn, build.to_owned());
        }
        let build = conn.and_then(|conn| self.builds.get(self.session_builds.get(&conn)?));
        let name = |delimiter: u16| build.map_or_else(|| format!("#{delimiter}"), |build| build.name(delimiter));
        let summary = match event.as_str() {
            "client-event" => value["delimiter"].as_u64().map_or_else(|| "unparsed frame".to_owned(), |delimiter| name(delimiter as u16)),
            "sent-event" => data::opcodes(value["hex"].as_str().unwrap_or("")).iter().map(|&opcode| name(opcode)).collect::<Vec<_>>().join(", "),
            _ => {
                let mut fields = value.as_object().cloned().unwrap_or_default();
                for key in ["utc", "event", "conn", "hex"] {
                    fields.remove(key);
                }
                Value::Object(fields).to_string()
            }
        };
        let utc = value["utc"].as_str().unwrap_or("");
        let time = utc.get(11..19).unwrap_or(utc).to_owned();
        let text = format!("{event} {summary} {value}").to_lowercase();
        if self.records.len() == RECORDS {
            self.records.pop_front();
            self.record = self.record.and_then(|index| index.checked_sub(1));
        }
        self.records.push_back(Record { time, event, conn, summary, text, value });
    }

    fn navigation(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.heading(RichText::new("BattleCat").strong());
        ui.label("Server");
        ui.add_space(12.0);
        let (color, text) = self.status_text();
        ui.horizontal(|ui| {
            dot(ui, color);
            ui.label(text);
        });
        ui.add_space(16.0);
        let worker_count = self.extensions.as_ref()
            .and_then(|res| res.as_ref().ok())
            .and_then(|v| v["workers"].as_array())
            .map_or(0, Vec::len);
        for (page, label) in [(Page::Overview, "Overview"), (Page::Matches, "Matches"), (Page::Workers, "Workers"), (Page::Sessions, "Sessions"), (Page::Players, "Players"), (Page::Rewards, "Rewards track"),
                              (Page::Settings, "Settings"), (Page::DataPacks, "Data packs"), (Page::Developer, "Developer"), (Page::Advanced, "Advanced")] {
            let text = if page == Page::Sessions && !self.sessions.is_empty() { format!("{label} ({})", self.sessions.len()) }
                       else if page == Page::Workers && worker_count > 0 { format!("{label} ({worker_count})") }
                       else { label.to_owned() };
            if ui.add_sized([ui.available_width(), 30.0], egui::Button::selectable(self.page == page, RichText::new(text).size(15.0))).clicked() {
                self.page = page;
            }
        }
    }

    fn status_text(&self) -> (Color32, String) {
        match (&self.services.state, self.running()) {
            (State::Stopping, _) => (YELLOW, "Stopping".into()),
            (State::Exited(_), false) => (RED, "Stopped with an error".into()),
            (_, true) => (GREEN, "Running".into()),
            (State::Running, false) => (YELLOW, "Starting".into()),
            (_, false) => (Color32::GRAY, "Stopped".into()),
        }
    }

    fn server_buttons(&mut self, ui: &mut egui::Ui) {
        let managed = self.services.running();
        ui.horizontal(|ui| {
            let big = |text: &str| egui::Button::new(RichText::new(text).size(15.0)).min_size(egui::vec2(120.0, 32.0));
            if ui.add_enabled(!managed && !self.running(), big("Start server")).clicked() {
                self.start(ui.ctx());
            }
            if ui.add_enabled(managed, big("Stop server")).clicked() {
                self.services.stop();
                self.log("Server stopping".into());
            }
            if ui.add_enabled(managed, big("Restart server")).clicked() {
                self.services.stop();
                self.restart = true;
                self.log("Server restarting".into());
            }
        });
        if self.running() && !managed {
            ui.label(RichText::new("This server was started outside the panel (Start-Server.bat). Stop it in its own window.").weak());
        }
        if let State::Exited(error) = &self.services.state {
            ui.colored_label(RED, error);
            ui.label("The Advanced page's Server output shows the details.");
        }
    }

    fn overview(&mut self, ui: &mut egui::Ui) {
        ui.heading("Overview");
        ui.add_space(8.0);
        card(ui, |ui| {
            let (color, text) = self.status_text();
            ui.horizontal(|ui| {
                dot(ui, color);
                ui.label(RichText::new(text).size(20.0).strong());
            });
            ui.add_space(6.0);
            self.server_buttons(ui);
        });
        let (unserved, updates) = (self.unserved_seasons(), self.pack_updates());
        if !unserved.is_empty() || !updates.is_empty() {
            let mut open = false;
            card(ui, |ui| {
                if !unserved.is_empty() {
                    ui.colored_label(YELLOW, format!("Not served until its data pack is installed: {}.", unserved.join(", ")));
                }
                if !updates.is_empty() {
                    ui.label(format!("Data pack update available: {}.", updates.join(", ")));
                }
                open = ui.button("Data packs").clicked();
            });
            if open { self.page = Page::DataPacks; }
        }
        card(ui, |ui| {
            egui::Grid::new("overview").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
                ui.label("Players online");
                ui.label(RichText::new((self.sessions.len() + self.worker_sessions.len()).to_string()).strong());
                ui.end_row();
                ui.label("Running for");
                ui.label(self.status.as_ref().map_or("-".into(), |status| duration(status["uptimeSeconds"].as_u64().unwrap_or(0))));
                ui.end_row();
                ui.label("Worlds");
                ui.label(self.status.as_ref().map_or("-".into(), |status| worlds(&status["worlds"])))
                    .on_hover_text("Running main menus, Practice ranges and matches against the server's limit, the tick rate,                         the busiest world's share of one CPU core and its slowest tick in the last second.");
                ui.end_row();
                ui.label("Seasons");
                let seasons: Vec<String> = match &self.status {
                    Some(status) => status["listeners"].as_array().into_iter().flatten()
                        .filter_map(|listener| listener["build"].as_str()).map(|build| self.season(build)).collect(),
                    None => self.form.as_ref().map(|form| form.seasons.iter().filter(|(_, allowed)| **allowed)
                        .map(|(folder, _)| self.season(folder)).collect()).unwrap_or_default(),
                };
                ui.label(seasons.join(", "));
                ui.end_row();
                ui.label("Players connect to");
                ui.label(self.address()).on_hover_text("Players add this address as a server in their launcher.");
                ui.end_row();
            });
        });
        card(ui, |ui| {
            ui.label(RichText::new("Recent activity").strong());
            if self.activity.is_empty() {
                ui.label(RichText::new("Nothing yet.").weak());
            }
            for (time, text) in &self.activity {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(time).weak().monospace());
                    ui.label(text);
                });
            }
        });
    }

    fn address(&self) -> String {
        let Ok(form) = &self.form else { return "-".into() };
        if !form.public_url.is_empty() {
            return form.public_url.clone();
        }
        let port = form.ports.iter().find(|(key, _)| key == "BackendPort").map_or(443, |(_, port)| *port);
        let address = format!("https://{}{}", form.public_address, if port == 443 { String::new() } else { format!(":{port}") });
        if form.public_address == "127.0.0.1" { format!("{address} (this computer only)") } else { address }
    }

    fn workers_page(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Workers");
            if ui.button("Refresh").clicked() {
                self.extensions_polled = None;
            }
        });
        ui.label(RichText::new("Regional Extension VPS workers connected to this server's Extension Hub.").weak());
        ui.add_space(8.0);
        let data = match &self.extensions {
            None => {
                card(ui, |ui| { ui.label("Loading extension worker status from proxy..."); });
                return;
            }
            Some(Err(error)) => {
                card(ui, |ui| {
                    ui.colored_label(RED, format!("Could not query proxy extensions: {error}"));
                });
                return;
            }
            Some(Ok(v)) => v.clone(),
        };
        let enabled = data["enabled"].as_bool().unwrap_or(false);
        if !enabled {
            card(ui, |ui| {
                ui.horizontal(|ui| {
                    dot(ui, Color32::GRAY);
                    ui.label(RichText::new("Extension Hub is disabled").strong());
                });
                ui.add_space(4.0);
                ui.label(RichText::new("Set XD_EXTENSIONS_ENABLED=true and XD_EXTENSIONS_SECRET on Main to accept regional Extension VPS workers.").weak());
            });
            return;
        }
        let workers = data["workers"].as_array().cloned().unwrap_or_default();
        let worker_players: u64 = workers.iter().filter_map(|w| w["players"].as_u64()).sum();
        let worker_worlds: u64 = workers.iter().filter_map(|w| w["worlds"].as_u64()).sum();
        let main_players = self.sessions.len() as u64;
        let local_region = data["localRegion"].as_str().unwrap_or("EU");
        let local_label = data["localLabel"].as_str().unwrap_or("EU (Main)");
        let hub_port = data["port"].as_u64().unwrap_or(11009);
        let enforce_version = data["enforceVersion"].as_bool().unwrap_or(true);
        let required_version = data["requiredVersion"].as_str().filter(|s| !s.is_empty());

        card(ui, |ui| {
            ui.horizontal(|ui| {
                dot(ui, GREEN);
                ui.label(RichText::new(format!("Extension Hub active  ·  {local_label} ({local_region})")).size(16.0).strong());
            });
            ui.add_space(6.0);
            egui::Grid::new("workers_summary").num_columns(4).spacing([24.0, 6.0]).show(ui, |ui| {
                ui.label(RichText::new("Connected workers").weak());
                ui.label(RichText::new(workers.len().to_string()).strong());
                ui.label(RichText::new("Hub port").weak());
                ui.label(RichText::new(format!("{hub_port}/tcp")).monospace());
                ui.end_row();

                ui.label(RichText::new("Players (Main / Workers)").weak());
                ui.label(RichText::new(format!("{main_players} / {worker_players}  (total {})", main_players + worker_players)).strong());
                ui.label(RichText::new("Worker worlds").weak());
                ui.label(RichText::new(worker_worlds.to_string()).strong());
                ui.end_row();

                ui.label(RichText::new("Version check").weak());
                let ver_text = match (enforce_version, required_version) {
                    (true, Some(req)) => format!("Enforced ({req})"),
                    (true, None) => "Ready (set XD_EXTENSIONS_REQUIRED_VERSION)".into(),
                    (false, _) => "Disabled".into(),
                };
                ui.label(ver_text);
                ui.end_row();
            });
        });

        ui.add_space(6.0);
        if workers.is_empty() {
            card(ui, |ui| {
                ui.label(RichText::new("No Extension VPS workers connected yet.").weak());
                ui.label(RichText::new("Start a worker with docker-compose.extension.yml pointing XD_EXTENSION_HUB to this server's port 11009.").weak());
            });
            return;
        }

        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        egui::ScrollArea::vertical().id_salt("workers_list").auto_shrink([false, false]).show(ui, |ui| {
            for worker in &workers {
                let id = worker["id"].as_str().unwrap_or("-");
                let region = worker["region"].as_str().unwrap_or("-");
                let label = worker["label"].as_str().unwrap_or(region);
                let addr = worker["publicAddress"].as_str().unwrap_or("-");
                let ping_port = worker["pingPort"].as_u64().unwrap_or(20001);
                let version = worker["version"].as_str().unwrap_or("-");
                let players = worker["players"].as_u64().unwrap_or(0);
                let max_players = worker["maxPlayers"].as_u64().unwrap_or(0);
                let worlds_now = worker["worlds"].as_u64().unwrap_or(0);
                let max_worlds = worker["maxWorlds"].as_u64().unwrap_or(256).max(1);
                let connected_at = worker["connectedAt"].as_u64().unwrap_or(0);
                let heard_at = worker["heardAt"].as_u64().unwrap_or(0);
                let uptime_s = now_ms.saturating_sub(connected_at) / 1000;
                let heard_s = now_ms.saturating_sub(heard_at) / 1000;
                let builds: Vec<&str> = worker["builds"].as_array()
                    .map(|a| a.iter().filter_map(|v| v.as_str()).collect())
                    .unwrap_or_default();
                let load = (worlds_now as f32 / max_worlds as f32).clamp(0.0, 1.0);
                let health_color = if heard_s > 15 { RED } else if load > 0.85 { YELLOW } else { GREEN };

                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        dot(ui, health_color);
                        ui.label(RichText::new(format!("{label}  ({region})")).size(15.0).strong());
                        ui.label(RichText::new(format!("id: {id}")).weak().monospace());
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(RichText::new(format!("v{version}")).monospace().color(
                                if required_version.is_some_and(|req| req != version) { YELLOW } else { GREEN }
                            ));
                        });
                    });
                    ui.add_space(4.0);
                    egui::Grid::new(format!("worker_{id}")).num_columns(4).spacing([20.0, 4.0]).show(ui, |ui| {
                        ui.label(RichText::new("Endpoint").weak());
                        ui.label(RichText::new(format!("{addr}  (ping :{ping_port})")).monospace());
                        ui.label(RichText::new("Players").weak());
                        let players_text = if max_players > 0 {
                            format!("{players} / {max_players}")
                        } else {
                            format!("{players} / unlimited")
                        };
                        ui.label(RichText::new(players_text).strong());
                        ui.end_row();

                        ui.label(RichText::new("Worlds").weak());
                        ui.horizontal(|ui| {
                            ui.add(egui::ProgressBar::new(load).desired_width(110.0).text(format!("{worlds_now} / {max_worlds}")));
                        });
                        ui.label(RichText::new("Player cap (0 = none)").weak());
                        ui.horizontal(|ui| {
                            let draft = self.worker_limits.entry(id.to_owned()).or_insert_with(|| max_players.to_string());
                            ui.add(egui::TextEdit::singleline(draft).desired_width(60.0));
                            if ui.button("Set").clicked() {
                                if let Ok(limit) = draft.trim().parse::<u32>() {
                                    self.admin.send_proxy(
                                        Purpose::Action(format!("Set player cap for {id} to {limit}")),
                                        &format!("extension-limit {id} {limit}"),
                                    );
                                    self.admin.send_proxy(Purpose::Extensions, "extensions");
                                }
                            }
                        });
                        ui.end_row();

                        ui.label(RichText::new("Builds").weak());
                        ui.label(if builds.is_empty() { "-".into() } else { builds.join(", ") });
                        ui.label(RichText::new("Uptime / Heartbeat").weak());
                        ui.label(format!("{}  ·  {}s ago", duration(uptime_s), heard_s));
                        ui.end_row();
                    });
                });
            }
        });
    }

    fn sessions_page(&mut self, ui: &mut egui::Ui) {
        let total = self.sessions.len();
        let match_count = self.sessions.iter().filter(|s| s.world == "match").count();
        let practice_count = self.sessions.iter().filter(|s| s.world == "practice").count();
        let menu_count = self.sessions.iter().filter(|s| s.world == "menu").count();

        ui.horizontal(|ui| {
            ui.heading("Sessions");
            if total > 0 {
                ui.label(RichText::new(format!("{total} online")).weak());
            }
        });
        ui.add_space(4.0);
        if self.sessions.is_empty() {
            card(ui, |ui| {
                ui.label(if self.running() { "No players are connected." } else { "The server is not running." });
            });
            return;
        }

        // Compact filter + search toolbar
        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.session_filter, SessionFilter::All, format!("All ({total})"));
            ui.selectable_value(&mut self.session_filter, SessionFilter::Match, format!("Matches ({match_count})"));
            ui.selectable_value(&mut self.session_filter, SessionFilter::Practice, format!("Practice ({practice_count})"));
            ui.selectable_value(&mut self.session_filter, SessionFilter::Menu, format!("Menu ({menu_count})"));
            ui.separator();
            ui.checkbox(&mut self.session_grouped, "Group by match");
            ui.separator();
            ui.add(egui::TextEdit::singleline(&mut self.session_search)
                .desired_width(210.0)
                .hint_text("Search player, profile or #id..."));
            if !self.session_search.is_empty() && ui.button("×").on_hover_text("Clear search").clicked() {
                self.session_search.clear();
            }
        });
        ui.add_space(6.0);

        let query = self.session_search.trim().to_lowercase();
        let filtered: Vec<usize> = self.sessions.iter().enumerate().filter(|(_, s)| {
            let cat_ok = match self.session_filter {
                SessionFilter::All => true,
                SessionFilter::Match => s.world == "match",
                SessionFilter::Practice => s.world == "practice",
                SessionFilter::Menu => s.world == "menu",
            };
            if !cat_ok { return false; }
            if query.is_empty() { return true; }
            let name = self.player_name(s.id).to_lowercase();
            name.contains(&query)
                || s.profile.to_lowercase().contains(&query)
                || s.world.to_lowercase().contains(&query)
                || s.id.to_string().contains(&query)
                || s.instance.to_string().contains(&query)
        }).map(|(i, _)| i).collect();

        let mut chosen = None;
        let render_row = |ui: &mut egui::Ui, session: &Session, name: &str, season: &str, selected: bool| -> bool {
            let dot_color = match session.world.as_str() {
                "match" => GREEN,
                "practice" => YELLOW,
                _ => Color32::from_rgb(130, 160, 210),
            };
            let world_tag = match session.world.as_str() {
                "match" => format!("Match #{}", session.instance),
                "practice" => "Practice".into(),
                "menu" => "Menu".into(),
                other => world_name(other).to_owned(),
            };
            let text = format!("{name}  ·  {world_tag}  ·  {season}  ·  {}", duration(session.connected));
            ui.horizontal(|ui| {
                dot(ui, dot_color);
                ui.add_sized([ui.available_width(), 24.0],
                    egui::Button::selectable(selected, RichText::new(text).size(13.0))).clicked()
            }).inner
        };

        ui.columns(2, |columns| {
            columns[0].label(RichText::new(format!("Showing {} of {total} sessions", filtered.len())).small().weak());
            columns[0].add_space(4.0);
            egui::ScrollArea::vertical().id_salt("session list").auto_shrink([false, false]).show(&mut columns[0], |ui| {
                if filtered.is_empty() {
                    ui.label(RichText::new("No sessions match the current filter.").weak());
                    return;
                }
                if self.session_grouped {
                    // Group active match sessions by world instance so 60+ sessions stay super readable.
                    let mut matches_by_instance: BTreeMap<u64, Vec<usize>> = BTreeMap::new();
                    let mut practice_rows: Vec<usize> = Vec::new();
                    let mut menu_rows: Vec<usize> = Vec::new();
                    for idx in &filtered {
                        let s = &self.sessions[*idx];
                        if s.world == "match" {
                            matches_by_instance.entry(s.instance).or_default().push(*idx);
                        } else if s.world == "practice" {
                            practice_rows.push(*idx);
                        } else {
                            menu_rows.push(*idx);
                        }
                    }
                    if !matches_by_instance.is_empty() {
                        for (instance, indices) in matches_by_instance {
                            let season = self.season(&self.sessions[indices[0]].build);
                            let header = format!("Match #{instance}  ·  {} players  ·  {season}", indices.len());
                            egui::CollapsingHeader::new(RichText::new(header).strong().color(GREEN))
                                .id_salt(("match_group", instance))
                                .default_open(indices.iter().any(|i| self.selected == Some(self.sessions[*i].id)) || matches_by_instance_default_open(filtered.len()))
                                .show(ui, |ui| {
                                    for idx in indices {
                                        let s = &self.sessions[idx];
                                        let name = self.player_name(s.id);
                                        let season = self.season(&s.build);
                                        if render_row(ui, s, &name, &season, self.selected == Some(s.id)) {
                                            chosen = Some(s.id);
                                        }
                                    }
                                });
                        }
                    }
                    if !practice_rows.is_empty() {
                        egui::CollapsingHeader::new(RichText::new(format!("Practice  ·  {} players", practice_rows.len())).strong().color(YELLOW))
                            .id_salt("practice_group")
                            .default_open(true)
                            .show(ui, |ui| {
                                for idx in practice_rows {
                                    let s = &self.sessions[idx];
                                    let name = self.player_name(s.id);
                                    let season = self.season(&s.build);
                                    if render_row(ui, s, &name, &season, self.selected == Some(s.id)) {
                                        chosen = Some(s.id);
                                    }
                                }
                            });
                    }
                    if !menu_rows.is_empty() {
                        egui::CollapsingHeader::new(RichText::new(format!("Main Menu  ·  {} players", menu_rows.len())).strong())
                            .id_salt("menu_group")
                            .default_open(menu_rows.len() <= 20 || !query.is_empty())
                            .show(ui, |ui| {
                                for idx in menu_rows {
                                    let s = &self.sessions[idx];
                                    let name = self.player_name(s.id);
                                    let season = self.season(&s.build);
                                    if render_row(ui, s, &name, &season, self.selected == Some(s.id)) {
                                        chosen = Some(s.id);
                                    }
                                }
                            });
                    }
                } else {
                    for idx in &filtered {
                        let s = &self.sessions[*idx];
                        let name = self.player_name(s.id);
                        let season = self.season(&s.build);
                        if render_row(ui, s, &name, &season, self.selected == Some(s.id)) {
                            chosen = Some(s.id);
                        }
                    }
                }
            });
            egui::ScrollArea::vertical().id_salt("session details").auto_shrink([false, false]).show(&mut columns[1], |ui| {
                match self.selected.and_then(|id| self.sessions.iter().position(|session| session.id == id)) {
                    Some(index) => self.session_details(ui, index),
                    None => {
                        card(ui, |ui| {
                            ui.label(RichText::new("Select a session on the left to inspect or manage it.").weak());
                        });
                    }
                }
            });
        });
        if let Some(id) = chosen.filter(|id| self.selected != Some(*id)) {
            self.selected = Some(id);
            self.state = None;
            self.feedback = None;
            self.disconnect = None;
            self.polled = None;
        }
    }

    fn session_details(&mut self, ui: &mut egui::Ui, index: usize) {
        let session = &self.sessions[index];
        let (id, practice) = (session.id, session.practice);
        let name = self.player_name(id);
        let title = format!("{} - {}", world_name(&session.world), self.season(&session.build));
        let gameplay = session.world != "menu";
        let in_match = session.world == "match";
        let world_members: Vec<u64> = self.sessions.iter()
            .filter(|other| other.instance == session.instance && other.world != "menu").map(|other| other.id).collect();
        let connected = session.connected;
        ui.label(RichText::new(title).size(18.0).strong());
        ui.label(format!("Running for {}", duration(connected)));
        ui.add_space(6.0);
        let practice_state = self.state.as_ref().and_then(|state| state.get("practice")).filter(|practice| !practice.is_null()).cloned();
        let playing = practice_state.as_ref().is_some_and(|practice| practice["phase"] == "Playing");
        let mut commands: Vec<(String, String)> = Vec::new();
        if practice {
            card(ui, |ui| {
                ui.label(RichText::new("Match").strong());
                if !playing {
                    ui.label(RichText::new("Available once the player is in the Practice Zone.").weak());
                }
                ui.add_enabled_ui(playing, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("Time left");
                        time_left_field(ui, &mut self.time_left);
                        if ui.button("Set").on_hover_text("When the time runs out, the player returns to the main menu.").clicked() {
                            commands.push((format!("timeleft {id} {}", self.time_left),
                                format!("Set the time left for {name} to {}", minutes_seconds(self.time_left))));
                        }
                        if ui.button("End session").on_hover_text("Returns the player to the main menu.").clicked() {
                            commands.push((format!("timeleft {id} 1"), format!("Ended the Practice session of {name}")));
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Refill everyone's ammo").on_hover_text(REFILL_HELP).clicked() {
                            commands.push((format!("refill {id}"), format!("Refilled ammo for {name}")));
                        }
                        if ui.button("Respawn everyone").clicked() {
                            commands.push((format!("spawn {id}"), format!("Respawned {name}")));
                        }
                    });
                });
            });
        }
        if in_match {
            card(ui, |ui| {
                ui.label(RichText::new("Match").strong());
                ui.label(RichText::new("Applies to everyone in this match.").weak());
                ui.horizontal(|ui| {
                    ui.label("Time left");
                    time_left_field(ui, &mut self.time_left);
                    if ui.button("Set").on_hover_text("Available once the match is running.").clicked() {
                        commands.push((format!("timeleft {id} {}", self.time_left),
                            format!("Set the match's time left to {}", minutes_seconds(self.time_left))));
                    }
                    if ui.button("End match").on_hover_text("Ends the match now: results, then everyone returns to the main menu.").clicked() {
                        commands.push((format!("timeleft {id} 1"), "Ended the match".to_owned()));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Score");
                    ui.add(egui::DragValue::new(&mut self.scores[0]).range(0..=100_000).prefix("Alpha "));
                    ui.add(egui::DragValue::new(&mut self.scores[1]).range(0..=100_000).prefix("Bravo "));
                    if ui.button("Set").on_hover_text("Kills keep counting from these scores.").clicked() {
                        commands.push((format!("score {id} {} {}", self.scores[0], self.scores[1]),
                            format!("Set the score to {} : {}", self.scores[0], self.scores[1])));
                    }
                });
                ui.horizontal_wrapped(|ui| {
                    for (label, verb, done) in [("Respawn everyone", "spawn", "Respawned everyone"),
                        ("Heal everyone", "heal", "Restored everyone's health"), ("Refill everyone's ammo", "refill", "Refilled everyone's ammo")] {
                        if ui.button(label).clicked() {
                            commands.extend(world_members.iter().map(|member| (format!("{verb} {member}"), done.to_owned())));
                        }
                    }
                });
            });
        }
        card(ui, |ui| {
            ui.label(RichText::new("Players").strong());
            ui.horizontal(|ui| {
                ui.label(RichText::new(&name).size(16.0));
                // The server's Playing phase starts when the faction menu opens: the client
                // confirms its current loadout then, and the player spawns behind the menu.
                ui.label(RichText::new(if !gameplay { "In the main menu" } else if playing { "Playing" } else { "Joining" }).weak());
            });
            if gameplay {
                team_controls(ui, id, &name, self.states.get(&id), &mut commands);
            }
            if let Some(state) = &practice_state {
                let named = |guid: &Value| guid.as_str().map(|guid| self.content.names.get(guid).cloned().unwrap_or_else(|| "Unknown".into()));
                for (label, value) in [("Loadout", named(&state["loadout"])), ("Ability", named(&state["ability"]))] {
                    if let Some(value) = value {
                        ui.label(format!("{label}: {value}"));
                    }
                }
                anti_cheat(ui, &state["antiCheat"]);
            }
            ui.add_space(4.0);
            if gameplay {
                ui.add_enabled_ui(playing, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Health");
                        ui.add(egui::DragValue::new(&mut self.health).range(1..=1000));
                        if ui.button("Set").clicked() {
                            commands.push((format!("health {id} {}", self.health), format!("Set the health of {name} to {}", self.health)));
                        }
                        if ui.button("Heal").on_hover_text("Restores the faction's full health.").clicked() {
                            commands.push((format!("heal {id}"), format!("Restored full health for {name}")));
                        }
                        if ui.button(RichText::new("Kill").color(RED))
                            .on_hover_text("Sets health to zero.").clicked() {
                            commands.push((format!("kill {id}"), format!("Set the health of {name} to zero")));
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Refill ammo").on_hover_text(REFILL_HELP).clicked() {
                            commands.push((format!("refill {id}"), format!("Refilled ammo for {name}")));
                        }
                        if ui.button("Respawn").on_hover_text("Full health and fresh equipment, at the Practice entrance or the team spawn farthest from enemies. Applies pending loadout and faction changes.").clicked() {
                            commands.push((format!("spawn {id}"), format!("Respawned {name}")));
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Charge ultimate").on_hover_text("Fills the ultimate meter.").clicked() {
                            commands.push((format!("charge {id}"), format!("Charged the ultimate of {name}")));
                        }
                    });
                    // Cheats last until the player leaves this match or Practice session.
                    ui.horizontal_wrapped(|ui| {
                        for (key, verb, label, help) in [("godmode", "godmode", "God mode", "Ignores all gameplay damage."),
                            ("infiniteAmmo", "ammo", "Infinite ammo", "Reserve ammunition refills after every shot and reload.")] {
                            // Practice always refills reserves.
                            if verb == "ammo" && !in_match { continue; }
                            let mut on = practice_state.as_ref().is_some_and(|state| state[key] == true);
                            if ui.checkbox(&mut on, label).on_hover_text(help).changed() {
                                let (state, done) = if on { ("on", "Enabled") } else { ("off", "Disabled") };
                                commands.push((format!("{verb} {id} {state}"), format!("{done} {} for {name}", label.to_lowercase())));
                            }
                        }
                        if in_match {
                            let mut unlimited = practice_state.as_ref().is_some_and(|state| state["unlimited"] == true);
                            if ui.checkbox(&mut unlimited, "Unlimited abilities")
                                .on_hover_text("Ability and ultimate are ready again right after each use, as in Practice.").changed() {
                                let (verb, done) = if unlimited { ("on", "Enabled") } else { ("off", "Disabled") };
                                commands.push((format!("unlimited {id} {verb}"), format!("{done} unlimited abilities for {name}")));
                            }
                        }
                    });
                });
            }
            // A disconnect appears as a network error; in the menu it can leave an endless loader.
            if gameplay {
                if self.disconnect == Some(id) {
                    ui.label(format!("Disconnect {name}? The game shows a connection error (DELTA-24)."));
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("Disconnect").color(RED)).clicked() {
                            commands.push((format!("kick {id}"), format!("Disconnected {name}")));
                            self.disconnect = None;
                        } else if ui.button("Cancel").clicked() {
                            self.disconnect = None;
                        }
                    });
                } else if ui.button(RichText::new("Disconnect player").color(RED)).clicked() {
                    self.disconnect = Some(id);
                }
            }
        });
        if let Some((ok, text)) = &self.feedback {
            ui.colored_label(if *ok { GREEN } else { RED }, text);
        }
        for (command, description) in commands {
            self.act(command, description);
        }
    }

    fn refresh_remote_live(&mut self) {
        self.remote_live.polled = true;
        self.admin.send_backend(Purpose::RemoteMaxPlayers, "max-players");
        self.admin.send_backend(Purpose::RemoteBypassRoles, "queue-bypass-roles");
        self.admin.send_backend(Purpose::RemoteHostingModes, "hosting-modes");
        self.admin.send_backend(Purpose::RemoteXpEvents, "xp-events");
        self.admin.send_backend(Purpose::RemoteUnlocks, "unlocks");
        self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
    }

    fn remote_settings_page(&mut self, ui: &mut egui::Ui, host: &str) {
        if !self.remote_live.polled {
            self.refresh_remote_live();
        }
        ui.heading("Remote live settings");
        ui.colored_label(
            YELLOW,
            format!("Connected remotely to {host} — local server.ini editing is locked to prevent overwriting production settings."),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            if ui.button("Refresh from server").clicked() {
                self.refresh_remote_live();
            }
            if let Some(err) = &self.remote_live.last_error {
                ui.colored_label(RED, err);
            }
        });
        ui.add_space(8.0);

        card(ui, |ui| {
            ui.label(RichText::new("Player limit & Queue (live)").strong());
            if !self.remote_live.loaded_max {
                ui.label(RichText::new("Loading from remote backend...").weak());
            } else {
                ui.label(format!(
                    "Online: {}   ·   Queued: {}   ·   Current mode: {}",
                    self.remote_live.active,
                    self.remote_live.queued,
                    if !self.remote_live.limit_enabled {
                        "Unlimited".to_owned()
                    } else if self.remote_live.max_players == 0 {
                        "Maintenance (0 players — staff bypass only)".to_owned()
                    } else {
                        format!("Max {} players", self.remote_live.max_players)
                    }
                ));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.remote_live.limit_enabled, "Enable limit");
                    if self.remote_live.limit_enabled {
                        ui.add(egui::DragValue::new(&mut self.remote_live.max_players).range(0..=10000));
                    }
                    if ui.button("Apply").clicked() {
                        let next: i32 = if self.remote_live.limit_enabled { self.remote_live.max_players as i32 } else { -1 };
                        let label = match next {
                            -1 => "Disabled player limit (unlimited)".to_owned(),
                            0 => "Enabled maintenance mode (0 players, matchmaking locked)".to_owned(),
                            n => format!("Set max players to {n}"),
                        };
                        self.admin.send_backend(Purpose::Action(label), &format!("max-players {next}"));
                        self.admin.send_backend(Purpose::RemoteMaxPlayers, "max-players");
                        let lock = next == 0;
                        if lock || self.remote_live.matchmaking_locked {
                            self.remote_live.matchmaking_locked = lock;
                            self.admin.send_proxy(
                                Purpose::Action(if lock { "Locked matchmaking for maintenance" } else { "Unlocked matchmaking" }.into()),
                                &format!("matchmaking-lock {lock}"),
                            );
                            self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Quick presets:").weak());
                    if ui.button("Maintenance (0)").clicked() {
                        self.remote_live.limit_enabled = true;
                        self.remote_live.max_players = 0;
                        self.remote_live.matchmaking_locked = true;
                        self.admin.send_backend(Purpose::Action("Enabled maintenance mode (0 players)".into()), "max-players 0");
                        self.admin.send_backend(Purpose::RemoteMaxPlayers, "max-players");
                        self.admin.send_proxy(Purpose::Action("Locked matchmaking for maintenance".into()), "matchmaking-lock true");
                        self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
                    }
                    for cap in [100u32, 120, 150] {
                        if ui.button(format!("{cap}")).clicked() {
                            self.remote_live.limit_enabled = true;
                            self.remote_live.max_players = cap;
                            self.admin.send_backend(Purpose::Action(format!("Set max players to {cap}")), &format!("max-players {cap}"));
                            self.admin.send_backend(Purpose::RemoteMaxPlayers, "max-players");
                            if self.remote_live.matchmaking_locked {
                                self.remote_live.matchmaking_locked = false;
                                self.admin.send_proxy(Purpose::Action("Unlocked matchmaking".into()), "matchmaking-lock false");
                                self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
                            }
                        }
                    }
                    if ui.button("Unlimited").clicked() {
                        self.remote_live.limit_enabled = false;
                        self.admin.send_backend(Purpose::Action("Disabled player limit (unlimited)".into()), "max-players -1");
                        self.admin.send_backend(Purpose::RemoteMaxPlayers, "max-players");
                        if self.remote_live.matchmaking_locked {
                            self.remote_live.matchmaking_locked = false;
                            self.admin.send_proxy(Purpose::Action("Unlocked matchmaking".into()), "matchmaking-lock false");
                            self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
                        }
                    }
                });
            }
        });

        card(ui, |ui| {
            ui.label(RichText::new("Discord queue bypass role IDs (live)").strong());
            if !self.remote_live.loaded_bypass {
                ui.label(RichText::new("Loading from remote backend...").weak());
            } else {
                ui.label(RichText::new("Comma-separated Discord role IDs (e.g. Owner, Co-Owner) that bypass MaxPlayers & Maintenance mode.").weak());
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut self.remote_live.bypass_roles).desired_width(360.0).hint_text("123456789012345678, ..."));
                    if ui.button("Apply").clicked() {
                        let cleaned = self.remote_live.bypass_roles.trim().replace(' ', "");
                        let arg = if cleaned.is_empty() { "none".to_owned() } else { cleaned };
                        self.admin.send_backend(Purpose::Action("Updated queue bypass role IDs".into()), &format!("queue-bypass-roles {arg}"));
                        self.admin.send_backend(Purpose::RemoteBypassRoles, "queue-bypass-roles");
                    }
                });
            }
        });

        card(ui, |ui| {
            ui.label(RichText::new("Hosting modes (live)").strong());
            if !self.remote_live.loaded_hosting {
                ui.label(RichText::new("Loading from remote backend...").weak());
            } else {
                ui.add_enabled(self.remote_live.dedicated_available, egui::Checkbox::new(&mut self.remote_live.dedicated, "Dedicated server"));
                ui.add_enabled(self.remote_live.p2p_available, egui::Checkbox::new(&mut self.remote_live.p2p, "Peer-to-peer (player-hosted)"));
                let valid = self.remote_live.dedicated || self.remote_live.p2p;
                if ui.add_enabled(valid, egui::Button::new("Apply")).clicked() {
                    let cmd = format!("hosting-modes {} {}", self.remote_live.dedicated, self.remote_live.p2p);
                    self.admin.send_backend(Purpose::Action("Updated backend hosting modes".into()), &cmd);
                    self.admin.send_proxy(Purpose::Action("Updated proxy hosting modes".into()), &cmd);
                    self.admin.send_backend(Purpose::RemoteHostingModes, "hosting-modes");
                }
                if !valid {
                    ui.colored_label(RED, "At least one hosting mode must remain enabled.");
                }
            }
        });

        card(ui, |ui| {
            ui.label(RichText::new("Double XP events (2x live)").strong());
            if !self.remote_live.loaded_xp_events {
                ui.label(RichText::new("Loading from remote backend...").weak());
            } else {
                ui.label(RichText::new("Takes effect immediately at the end of every match (dedicated & P2P).").weak());
                ui.checkbox(&mut self.remote_live.double_weapon_xp, "2x Weapon XP");
                ui.checkbox(&mut self.remote_live.double_player_xp, "2x Player & Prestige XP");
                ui.checkbox(&mut self.remote_live.double_character_xp, "2x Character Mastery XP");
                if ui.button("Apply").clicked() {
                    let cmd = format!(
                        "xp-events {} {} {}",
                        self.remote_live.double_weapon_xp,
                        self.remote_live.double_player_xp,
                        self.remote_live.double_character_xp
                    );
                    self.admin.send_backend(Purpose::Action("Updated Double XP events".into()), &cmd);
                    self.admin.send_backend(Purpose::RemoteXpEvents, "xp-events");
                }
            }
        });

        card(ui, |ui| {
            ui.label(RichText::new("Unlocks for everyone (live)").strong());
            if !self.remote_live.loaded_unlocks {
                ui.label(RichText::new("Loading from remote backend...").weak());
            } else {
                ui.label(RichText::new("Checked categories are unlocked for all players (takes effect when they reload their inventory / restart the game).").weak());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for cat in self.remote_live.unlock_categories.clone() {
                        let mut on = self.remote_live.unlocked.contains(&cat);
                        if ui.checkbox(&mut on, &cat).changed() {
                            if on { self.remote_live.unlocked.insert(cat); }
                            else { self.remote_live.unlocked.remove(&cat); }
                        }
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        let arg = if self.remote_live.unlocked.is_empty() {
                            "none".to_owned()
                        } else {
                            self.remote_live.unlocked.iter().cloned().collect::<Vec<_>>().join(",")
                        };
                        self.admin.send_backend(Purpose::Action("Updated live unlocks for everyone".into()), &format!("unlocks {arg}"));
                        self.admin.send_backend(Purpose::RemoteUnlocks, "unlocks");
                    }
                    if ui.button("Unlock all").clicked() {
                        self.remote_live.unlocked = self.remote_live.unlock_categories.iter().cloned().collect();
                        self.admin.send_backend(Purpose::Action("Unlocked all categories for everyone".into()), "unlocks all");
                        self.admin.send_backend(Purpose::RemoteUnlocks, "unlocks");
                    }
                    if ui.button("Lock all").clicked() {
                        self.remote_live.unlocked.clear();
                        self.admin.send_backend(Purpose::Action("Locked all global unlock categories".into()), "unlocks none");
                        self.admin.send_backend(Purpose::RemoteUnlocks, "unlocks");
                    }
                });
            }
        });

        card(ui, |ui| {
            ui.label(RichText::new("Matchmaking & Bots (live)").strong());
            if !self.remote_live.loaded_matchmaking {
                ui.label(RichText::new("Loading from remote proxy...").weak());
            } else {
                ui.horizontal(|ui| {
                    ui.label("Map voting (s):");
                    ui.add(egui::DragValue::new(&mut self.remote_live.voting_seconds).range(5..=120));
                    ui.add_space(12.0);
                    ui.label("Player wait (s):");
                    ui.add(egui::DragValue::new(&mut self.remote_live.player_wait_seconds).range(0..=120));
                });
                ui.checkbox(&mut self.remote_live.bots_enabled, "Fill lobbies with bots (new lobbies)");
                ui.horizontal(|ui| {
                    if ui.button("Apply").clicked() {
                        let cmd = format!(
                            "matchmaking-settings {} {} {}",
                            self.remote_live.voting_seconds,
                            self.remote_live.player_wait_seconds,
                            self.remote_live.bots_enabled
                        );
                        self.admin.send_proxy(Purpose::Action("Updated live matchmaking settings".into()), &cmd);
                        self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
                    }
                    ui.add_space(12.0);
                    let lock_label = if self.remote_live.matchmaking_locked {
                        "Unlock matchmaking"
                    } else {
                        "Lock matchmaking (drain matches)"
                    };
                    if ui.button(lock_label).clicked() {
                        let next = !self.remote_live.matchmaking_locked;
                        self.remote_live.matchmaking_locked = next;
                        self.admin.send_proxy(
                            Purpose::Action(if next { "Locked matchmaking (no new matches)" } else { "Unlocked matchmaking" }.into()),
                            &format!("matchmaking-lock {next}"),
                        );
                        self.admin.send_proxy(Purpose::RemoteMatchmaking, "matchmaking-settings");
                    }
                });
                if self.remote_live.matchmaking_locked {
                    ui.colored_label(YELLOW, "Matchmaking is locked — active matches can finish, no new searches allowed.");
                }
            }
        });
    }

    fn settings_page(&mut self, ui: &mut egui::Ui) {
        if let Some(host) = self.remote_host.clone() {
            self.remote_settings_page(ui, &host);
            return;
        }
        ui.heading("Settings");
        ui.label(RichText::new("Changes take effect when the server restarts.").weak());
        ui.add_space(8.0);
        self.settings_actions(ui);
        if self.services.running() {
            if !self.remote_live.polled {
                self.remote_live.polled = true;
                self.admin.send_backend(Purpose::RemoteXpEvents, "xp-events");
            }
            card(ui, |ui| {
                ui.label(RichText::new("Double XP events (2x live)").strong());
                if !self.remote_live.loaded_xp_events {
                    ui.label(RichText::new("Loading from backend...").weak());
                } else {
                    ui.label(RichText::new("Takes effect immediately at the end of every match (dedicated & P2P).").weak());
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.remote_live.double_weapon_xp, "2x Weapon XP");
                        ui.checkbox(&mut self.remote_live.double_player_xp, "2x Player & Prestige XP");
                        ui.checkbox(&mut self.remote_live.double_character_xp, "2x Character Mastery XP");
                        if ui.button("Apply").clicked() {
                            let cmd = format!(
                                "xp-events {} {} {}",
                                self.remote_live.double_weapon_xp,
                                self.remote_live.double_player_xp,
                                self.remote_live.double_character_xp
                            );
                            self.admin.send_backend(Purpose::Action("Updated Double XP events".into()), &cmd);
                            self.admin.send_backend(Purpose::RemoteXpEvents, "xp-events");
                        }
                    });
                }
            });
            ui.add_space(4.0);
        } else {
            self.remote_live.polled = false;
            self.remote_live.loaded_xp_events = false;
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.settings_tab, SettingsTab::General, "General");
            ui.selectable_value(&mut self.settings_tab, SettingsTab::Advanced, "Advanced");
        });
        ui.separator();
        let tab = self.settings_tab;
        let builds = &self.builds;
        let store = &self.content.store;
        let confirm = &mut self.confirm_everyone;
        let show_discord_secret = &mut self.show_discord_secret;
        let form = match &mut self.form {
            Ok(form) => form,
            Err(error) => {
                ui.colored_label(RED, error.as_str());
                ui.label("Correct server.ini under Advanced > server.ini, then reopen this page.");
                return;
            }
        };
        egui::ScrollArea::vertical().id_salt(tab).auto_shrink([false, false]).show(ui, |ui| match tab {
            SettingsTab::General => {
                general_settings(ui, form, builds, store, confirm, show_discord_secret);
            }
            SettingsTab::Advanced => advanced_settings(ui, form),
        });
    }

    fn show_player(&mut self, profile: String) {
        self.player = Some(profile);
        self.summary.clear();
        self.flags.clear();
        self.chat = Ok(Value::Null);
        self.players_polled = None;
        self.confirm_player = None;
    }

    fn players_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Players");
        ui.label(RichText::new("Search accounts, manage teams, bans, and owned store items.").weak());
        if let Some((ok, text)) = &self.feedback {
            ui.colored_label(if *ok { GREEN } else { RED }, text);
        }
        ui.add_space(6.0);
        let players = match &self.players {
            Ok(players) => players.clone(),
            Err(error) => {
                ui.colored_label(RED, format!("{error}. Start the server to manage players."));
                return;
            }
        };
        if players.is_empty() {
            ui.label("No players yet. A player appears here after signing in for the first time.");
            return;
        }

        // The world each online player is in; a match or Practice counts before the menu.
        let mut online_world: HashMap<String, String> = HashMap::new();
        for (profile, world) in self.sessions.iter().map(|s| (&s.profile, &s.world)).chain(self.worker_sessions.iter().map(|s| (&s.profile, &s.world))) {
            let entry = online_world.entry(profile.clone()).or_insert_with(|| world.clone());
            if entry == "menu" {
                entry.clone_from(world);
            }
        }
        let total_players = players.len();
        let online_count = players.iter().filter(|p| p["id"].as_str().is_some_and(|id| online_world.contains_key(id))).count();
        let banned_count = players.iter().filter(|p| p["banned"].as_bool() == Some(true)).count();
        let chat_banned_count = players.iter().filter(|player| chat_banned_until(player) > 0).count();
        let flagged = |player: &Value| player["flaggedMatches"].as_u64().unwrap_or(0) > 0 && player["banned"].as_bool() != Some(true);
        let flagged_count = players.iter().filter(|player| flagged(player)).count();

        let mut searched = false;
        ui.horizontal_wrapped(|ui| {
            searched = ui.add(egui::TextEdit::singleline(&mut self.player_search)
                .desired_width(240.0)
                .hint_text("Search name, Discord ID or profile ID...")).changed();
            if !self.player_search.is_empty() && ui.button("×").on_hover_text("Clear search").clicked() {
                self.player_search.clear();
            }
            ui.separator();
            ui.selectable_value(&mut self.player_filter, PlayerFilter::All, format!("All ({total_players})"));
            ui.selectable_value(&mut self.player_filter, PlayerFilter::Online, format!("Online ({online_count})"));
            ui.selectable_value(&mut self.player_filter, PlayerFilter::Banned, format!("Banned ({banned_count})"));
            ui.selectable_value(&mut self.player_filter, PlayerFilter::ChatBanned, format!("Chat banned ({chat_banned_count})"));
            ui.selectable_value(&mut self.player_filter, PlayerFilter::Flagged, format!("Flagged ({flagged_count})"))
                .on_hover_text("Players with a match the anti-cheat flagged, and who are not banned.");
        });
        let mut commands = Vec::new();
        let mut game_commands = Vec::new();
        if self.player_filter == PlayerFilter::Flagged {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Sort:").small().weak());
                ui.selectable_value(&mut self.flagged_sort, FlaggedSort::Kd, "K/D");
                ui.selectable_value(&mut self.flagged_sort, FlaggedSort::Flags, "Most flags");
                ui.selectable_value(&mut self.flagged_sort, FlaggedSort::Recent, "Recent");
                ui.selectable_value(&mut self.flagged_sort, FlaggedSort::Name, "Name");
                ui.separator();
                if ui.small_button("Clean ground flags")
                    .on_hover_text("Remove legacy 'stayed without ground' false-positive flags from all players (keeps all other flags).")
                    .clicked()
                {
                    commands.push(("clear-flying-flags".to_owned(), "Cleaned legacy ground-detection flags".to_owned()));
                }
            });
        }
        ui.add_space(6.0);

        let query = self.player_search.trim().to_lowercase();
        let mut filtered: Vec<(&str, &str, bool, Option<&str>, u64, u64, u64, u64)> = players.iter().filter_map(|p| {
            let id = p["id"].as_str()?;
            let name = p["name"].as_str()?;
            let banned = p["banned"].as_bool() == Some(true);
            let world = online_world.get(id).map(String::as_str);
            let filter_ok = match self.player_filter {
                PlayerFilter::All => true,
                PlayerFilter::Online => world.is_some(),
                PlayerFilter::Banned => banned,
                PlayerFilter::ChatBanned => chat_banned_until(p) > 0,
                PlayerFilter::Flagged => flagged(p),
            };
            if !filter_ok { return None; }
            if !found_by(p, &query) { return None; }
            let flagged_matches = p["flaggedMatches"].as_u64().unwrap_or(0);
            let flagged_kills = p["flaggedKills"].as_u64().unwrap_or(0);
            let flagged_deaths = p["flaggedDeaths"].as_u64().unwrap_or(0);
            let last_flagged_at = p["lastFlaggedAt"].as_u64().unwrap_or(0);
            Some((id, name, banned, world, flagged_matches, flagged_kills, flagged_deaths, last_flagged_at))
        }).collect();
        if self.player_filter == PlayerFilter::Flagged {
            let kd = |kills: u64, deaths: u64| kills as f64 / deaths.max(1) as f64;
            filtered.sort_by(|a, b| match self.flagged_sort {
                FlaggedSort::Kd => kd(b.5, b.6).total_cmp(&kd(a.5, a.6))
                    .then_with(|| b.5.cmp(&a.5))
                    .then_with(|| b.4.cmp(&a.4))
                    .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())),
                FlaggedSort::Flags => b.4.cmp(&a.4)
                    .then_with(|| kd(b.5, b.6).total_cmp(&kd(a.5, a.6)))
                    .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())),
                FlaggedSort::Recent => b.7.cmp(&a.7)
                    .then_with(|| b.4.cmp(&a.4))
                    .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())),
                FlaggedSort::Name => b.3.is_some().cmp(&a.3.is_some())
                    .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())),
            });
        } else {
            // Sort online players first, then alphabetically by name.
            filtered.sort_by(|a, b| {
                b.3.is_some().cmp(&a.3.is_some())
                    .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            });
        }

        // A search shows the player it names, or the only one it leaves.
        let named = filtered.iter().find(|player| player.1.to_lowercase() == query).or(if let [only] = &filtered[..] { Some(only) } else { None });
        if searched && !query.is_empty() && let Some(&(id, ..)) = named && self.player.as_deref() != Some(id) { self.show_player(id.to_owned()); }

        let mut deleted = false;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(260.0);
                ui.label(RichText::new(format!("Showing {} of {total_players}", filtered.len())).small().weak());
                ui.add_space(4.0);
                egui::ScrollArea::vertical().id_salt("players").auto_shrink([false, false]).show(ui, |ui| {
                    if filtered.is_empty() {
                        ui.label(RichText::new("No players match your search.").weak());
                        return;
                    }
                    for (id, name, banned, world, flagged_matches, flagged_kills, flagged_deaths, _) in &filtered {
                        let selected = self.player.as_deref() == Some(*id);
                        let clicked = ui.horizontal(|ui| {
                            let color = if *banned { RED } else if world.is_some() { GREEN } else { Color32::from_gray(95) };
                            dot(ui, color);
                            let mut label = (*name).to_owned();
                            if self.player_filter == PlayerFilter::Flagged {
                                let kd = *flagged_kills as f64 / (*flagged_deaths).max(1) as f64;
                                label.push_str(&format!("  ·  {kd:.2} K/D ({flagged_matches})"));
                            } else if let Some(w) = world {
                                label.push_str(match *w {
                                    "match" => "  ·  Match",
                                    "practice" => "  ·  Practice",
                                    _ => "  ·  Menu",
                                });
                            }
                            if *banned { label.push_str("  [banned]"); }
                            ui.add_sized([ui.available_width(), 24.0],
                                egui::Button::selectable(selected, RichText::new(label).size(13.0))).clicked()
                        }).inner;
                        if clicked {
                            self.show_player((*id).to_owned());
                        }
                    }
                });
            });
            ui.separator();
            let Some(id) = self.player.clone() else {
                card(ui, |ui| {
                    ui.label(RichText::new("Select a player from the list to view or edit their account.").weak());
                });
                return;
            };
            let name = players.iter().find(|player| player["id"].as_str() == Some(id.as_str()))
                .and_then(|player| player["name"].as_str()).unwrap_or(&id).to_owned();
            let banned = players.iter().any(|player| player["id"].as_str() == Some(id.as_str()) && player["banned"].as_bool() == Some(true));
            let chat_banned = players.iter().find(|player| player["id"].as_str() == Some(id.as_str())).map_or(0, chat_banned_until);
            let discord = players.iter().find(|player| player["id"].as_str() == Some(id.as_str()))
                .and_then(|player| player["discordId"].as_str()).map(str::to_owned);
            let attachments_unlocked = players.iter().any(|player| player["id"].as_str() == Some(id.as_str()) && player["attachmentsUnlocked"].as_bool() == Some(true));
            let active: Vec<u64> = self.sessions.iter().filter(|session| session.profile == id).map(|session| session.id).collect();
            let current_world = online_world.get(id.as_str()).map(String::as_str);
            // The row would also line up what is inside the scroll area.
            ui.vertical(|ui| egui::ScrollArea::vertical().id_salt("player_details").auto_shrink([false, false]).show(ui, |ui| {
                for session in self.sessions.iter().filter(|session| session.profile == id && session.world != "menu") {
                    card(ui, |ui| {
                        ui.label(RichText::new(format!("{} — {}", world_name(&session.world), self.season(&session.build))).strong());
                        team_controls(ui, session.id, &name, self.states.get(&session.id), &mut game_commands);
                    });
                }
                card(ui, |ui| chat_card(ui, &id, &name, chat_banned, &self.chat, &mut commands));
                card(ui, |ui| {
                    ui.strong(format!("Recorded matches of {name}"));
                    ui.add_space(4.0);
                    egui::ScrollArea::both().id_salt("player_recordings").max_height(240.0).auto_shrink([false, true])
                        .show(ui, |ui| self.player_recordings.show(ui, Some(&id)));
                });
                card(ui, |ui| {
                    ui.horizontal(|ui| {
                        dot(ui, if banned { RED } else if current_world.is_some() { GREEN } else { Color32::GRAY });
                        ui.label(RichText::new(&name).size(17.0).strong());
                        if let Some(w) = current_world {
                            let server = self.worker_sessions.iter().find(|session| session.profile == id)
                                .map_or(String::new(), |session| format!(", {}", session.server));
                            ui.colored_label(GREEN, format!("Online ({}{server})", world_name(w)));
                        } else {
                            ui.label(RichText::new("Offline").weak());
                        }
                        if banned {
                            ui.colored_label(RED, "BANNED");
                        }
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&id).small().weak().monospace());
                        if ui.small_button("Copy ID").clicked() {
                            ui.ctx().copy_text(id.clone());
                        }
                    });
                    if let Some(discord) = &discord {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(format!("Discord {discord}")).small().weak().monospace());
                            if ui.small_button("Copy Discord ID").clicked() {
                                ui.ctx().copy_text(discord.clone());
                            }
                        });
                    }
                    if !self.flags.is_empty() {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.colored_label(RED, format!("Anti-cheat flags ({})", self.flags.len()));
                            if ui.small_button("Clear all flags").clicked() {
                                commands.push((format!("clear-flags {id}"), format!("Cleared all flags for {name}")));
                            }
                        });
                    }
                    for entry in &self.flags {
                        let time = entry["createdAt"].as_u64().unwrap_or(0);
                        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("a clock after 1970").as_secs().saturating_sub(time);
                        let match_id = entry["matchId"].as_str().unwrap_or("");
                        ui.horizontal(|ui| {
                            ui.colored_label(RED, format!("Flagged {} ago ({} kills, {} deaths)", duration(since), entry["kills"], entry["deaths"]));
                            let at = entry["recordingSeconds"].as_u64();
                            if !match_id.is_empty() {
                                self.player_recordings.watch_flagged(ui, match_id, &id, at);
                            }
                            if !match_id.is_empty() && ui.small_button("Dismiss").clicked() {
                                commands.push((format!("clear-flag {id} {match_id}"), format!("Dismissed flag for {name}")));
                            }
                        });
                        for flag in entry["flags"].as_array().into_iter().flatten() { ui.label(format!("    {}", flag["text"].as_str().unwrap_or(""))); }
                    }
                    ui.add_space(4.0);
                    ui.label(RichText::new("Checked categories are in this player's inventory. Changes apply at the next join.").weak());
                    ui.horizontal(|ui| {
                        for (label, verb, attach_verb, done) in [
                            ("Grant all", "grant", "unlock-attachments", "Granted all items to"),
                            ("Revoke all", "revoke", "lock-attachments", "Revoked all items from"),
                        ] {
                            if ui.button(label).clicked() {
                                for category in self.content.store.keys() {
                                    commands.push((format!("{verb} {id} {category}"), format!("{done} {name}")));
                                }
                                commands.push((format!("{attach_verb} {id}"), format!("{done} {name}")));
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Reset to default").clicked() {
                            self.confirm_player = Some("reset");
                        }
                        if banned {
                            if ui.button("Unban").clicked() {
                                commands.push((format!("unban {id}"), format!("Unbanned {name}")));
                            }
                        } else if ui.button(RichText::new("Ban").color(RED)).clicked() {
                            self.confirm_player = Some("ban");
                        }
                        if ui.button(RichText::new("Delete player").color(RED)).clicked() {
                            self.confirm_player = Some("delete");
                        }
                    });
                    match self.confirm_player {
                        Some("reset") => {
                            ui.label(format!("Reset {name}? Their inventory, cosmetics and loadouts return to default; categories unlocked for everyone stay."));
                            ui.horizontal(|ui| {
                                if ui.button(RichText::new("Reset").color(YELLOW)).clicked() {
                                    commands.push((format!("reset {id}"), format!("Reset {name} to default")));
                                    self.confirm_player = None;
                                } else if ui.button("Cancel").clicked() {
                                    self.confirm_player = None;
                                }
                            });
                        }
                        Some("ban") => {
                            ui.label(format!("Ban {name}? They are disconnected, on an extension VPS within 30 seconds, and cannot sign in until unbanned."));
                            ui.horizontal(|ui| {
                                if ui.button(RichText::new("Ban").color(RED)).clicked() {
                                    commands.push((format!("ban {id}"), format!("Banned {name}")));
                                    game_commands.extend(active.iter().map(|session| (format!("kick {session} banned"), format!("Disconnected {name}"))));
                                    self.confirm_player = None;
                                } else if ui.button("Cancel").clicked() {
                                    self.confirm_player = None;
                                }
                            });
                        }
                        Some(_) => {
                            ui.label(format!("Delete {name}? The account, profile saves, inventory, cosmetics and loadouts are removed. Signing in with the name again creates a new profile."));
                            ui.horizontal(|ui| {
                                if ui.button(RichText::new("Delete").color(RED)).clicked() {
                                    commands.push((format!("delete {id}"), format!("Deleted {name}")));
                                    self.confirm_player = None;
                                    deleted = true;
                                } else if ui.button("Cancel").clicked() {
                                    self.confirm_player = None;
                                }
                            });
                        }
                        None => {}
                    }
                    ui.add_space(4.0);
                    let mut attachments = attachments_unlocked;
                    if ui.checkbox(&mut attachments, "Weapon attachments (all weapons)")
                        .on_hover_text("Unlocks every weapon attachment regardless of weapon level. Applies on next game launch/sign-in.")
                        .changed()
                    {
                        let (verb, done) = if attachments { ("unlock-attachments", "Unlocked weapon attachments for") } else { ("lock-attachments", "Relocked weapon attachments for") };
                        commands.push((format!("{verb} {id}"), format!("{done} {name}")));
                    }
                    ui.add_space(4.0);
                    egui::Grid::new("player categories").num_columns(3).spacing([24.0, 6.0]).show(ui, |ui| {
                        for entry in &self.summary {
                            let (Some(category), Some(owned), Some(total)) =
                                (entry["category"].as_str(), entry["owned"].as_u64(), entry["total"].as_u64()) else { continue };
                            let mut checked = total > 0 && owned == total;
                            if ui.checkbox(&mut checked, words(category)).changed() {
                                let (verb, done) = if checked { ("grant", "Granted") } else { ("revoke", "Revoked") };
                                commands.push((format!("{verb} {id} {category}"), format!("{done} {} for {name}", words(category))));
                            }
                            ui.label(format!("{owned} / {total}"));
                            if entry["everyone"].as_bool() == Some(true) {
                                ui.colored_label(YELLOW, "unlocked for everyone");
                            } else {
                                ui.label("");
                            }
                            ui.end_row();
                        }
                    });
                });
            }));
        });
        if deleted {
            self.player = None;
            self.summary.clear();
        }
        for (command, description) in game_commands { self.act(command, description); }
        // Grant all sends one command per category; only the last one reports success.
        let count = commands.len();
        for (index, (command, description)) in commands.into_iter().enumerate() {
            let purpose = if index + 1 == count { Purpose::Inventory(description) } else { Purpose::Inventory(String::new()) };
            self.admin.send_backend(purpose, &command);
        }
    }

    fn settings_actions(&mut self, ui: &mut egui::Ui) {
        let changed = self.form.as_ref().ok() != self.saved_form.as_ref();
        ui.horizontal(|ui| {
            if ui.add_enabled(changed, egui::Button::new("Save")).clicked() {
                self.save_settings();
            }
            if ui.add_enabled(changed, egui::Button::new("Discard changes")).clicked() {
                self.load_settings();
                self.settings_note.clear();
            }
            if !changed && self.services.running() && !self.settings_note.is_empty() && ui.button("Restart server now").clicked() {
                self.services.stop();
                self.restart = true;
                self.settings_note.clear();
            }
            ui.label(&self.settings_note);
        });
    }

    fn developer_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Developer");
        ui.label(RichText::new("Content the game files hold but that was never released. Everything here is off by default; changes take effect when the server restarts.").weak());
        ui.add_space(8.0);
        self.settings_actions(ui);
        let unreleased = self.content.unreleased;
        let form = match &mut self.form {
            Ok(form) => form,
            Err(error) => {
                ui.colored_label(RED, error.as_str());
                return;
            }
        };
        card(ui, |ui| {
            ui.label(RichText::new("Store items").strong());
            ui.checkbox(&mut form.unreleased_store_items, format!("Unreleased store items ({unreleased})"));
            ui.label(RichText::new("Unlocked categories (Settings › Unlocked items) also grant placeholder items. Most have no image or name and show up as empty tiles.").weak());
        });
    }

    fn save_settings(&mut self) {
        self.settings = crate::settings::Settings::load(&self.server);
        let (Ok(settings), Ok(form)) = (&mut self.settings, &self.form) else { return };
        let previous = self.saved_form.clone();
        let saved_result = form.write(settings, &self.builds).and_then(|()| settings.save());
        let new_limit_enabled = form.player_limit_enabled;
        let new_max = form.max_players;
        let new_effective_max: i32 = if new_limit_enabled { new_max as i32 } else { -1 };
        let new_bypass = form.discord_queue_bypass_role_ids.trim().to_owned();
        let new_dedicated = form.dedicated_enabled;
        let new_p2p = form.p2p_enabled;
        let only_live_changed = previous.as_ref().is_some_and(|old| {
            let mut cmp = old.clone();
            cmp.player_limit_enabled = new_limit_enabled;
            cmp.max_players = new_max;
            cmp.discord_queue_bypass_role_ids = form.discord_queue_bypass_role_ids.clone();
            cmp.dedicated_enabled = new_dedicated;
            cmp.p2p_enabled = new_p2p;
            cmp == *form
        });
        let max_changed = previous.as_ref().is_none_or(|old| {
            let old_effective: i32 = if old.player_limit_enabled { old.max_players as i32 } else { -1 };
            old_effective != new_effective_max
        });
        let bypass_changed = previous.as_ref().is_none_or(|old| old.discord_queue_bypass_role_ids.trim() != new_bypass);
        let hosting_changed = previous.as_ref().is_none_or(|old| old.dedicated_enabled != new_dedicated || old.p2p_enabled != new_p2p);
        self.settings_note = match saved_result {
            Ok(()) => {
                self.saved_form = Some(form.clone());
                if self.running() {
                    if max_changed {
                        let label = match new_effective_max {
                            -1 => "Disabled player limit (unlimited)".to_owned(),
                            0 => "Enabled maintenance mode (0 players)".to_owned(),
                            n => format!("Set max players to {n}"),
                        };
                        self.admin.send_backend(Purpose::Action(label), &format!("max-players {new_effective_max}"));
                    }
                    if bypass_changed {
                        let arg = if new_bypass.is_empty() { "none".to_owned() } else { new_bypass.replace(' ', "") };
                        self.admin.send_backend(
                            Purpose::Action("Updated queue bypass role IDs".to_owned()),
                            &format!("queue-bypass-roles {arg}"),
                        );
                    }
                    if hosting_changed {
                        let cmd = format!("hosting-modes {new_dedicated} {new_p2p}");
                        self.admin.send_backend(Purpose::Action("Updated backend hosting modes".to_owned()), &cmd);
                        self.admin.send_proxy(Purpose::Action("Updated proxy hosting modes".to_owned()), &cmd);
                    }
                    if only_live_changed {
                        "Saved and applied live (restart only needed if enabling a mode that was off at startup).".into()
                    } else {
                        "Saved. Restart the server to apply the changes.".into()
                    }
                } else {
                    "Saved.".into()
                }
            }
            Err(error) => error,
        };
    }

    fn advanced(&mut self, ui: &mut egui::Ui) {
        ui.heading("Advanced");
        ui.label(RichText::new("Developer tools. Commands and packets go straight to the game server; type help in the console.").weak());
        ui.horizontal(|ui| {
            for (tool, label) in [(Tool::Console, "Console"), (Tool::Events, "Event log"), (Tool::Packets, "Send packet"),
                                  (Tool::Output, "Server output"), (Tool::File, "server.ini")] {
                ui.selectable_value(&mut self.tool, tool, label);
            }
        });
        ui.separator();
        match self.tool {
            Tool::Console => self.console_tool(ui),
            Tool::Events => self.events_tool(ui),
            Tool::Packets => self.packets_tool(ui),
            Tool::Output => self.output_tool(ui),
            Tool::File => self.file_tool(ui),
        }
    }

    fn console_tool(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false])
            .max_height(ui.available_height() - 40.0).show(ui, |ui| {
                for line in &self.console {
                    match line {
                        ConsoleLine::Command(command) => ui.label(RichText::new(format!("> {command}")).strong().monospace()),
                        ConsoleLine::Answer(answer) => ui.monospace(answer),
                        ConsoleLine::Error(error) => ui.label(RichText::new(error).monospace().color(RED)),
                    };
                }
            });
        let mut submit = false;
        ui.horizontal(|ui| {
            let response = ui.add(egui::TextEdit::singleline(&mut self.input).desired_width(ui.available_width() - 150.0)
                .hint_text("help, sessions, state <session>, ...").font(egui::TextStyle::Monospace));
            if response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter)) {
                submit = true;
                response.request_focus();
            }
            if response.has_focus() {
                let (up, down) = ui.input(|input| (input.key_pressed(egui::Key::ArrowUp), input.key_pressed(egui::Key::ArrowDown)));
                if up && !self.history.is_empty() {
                    let at = self.history_at.map_or(self.history.len() - 1, |at| at.saturating_sub(1));
                    self.history_at = Some(at);
                    self.input = self.history[at].clone();
                }
                if down && let Some(at) = self.history_at {
                    self.history_at = (at + 1 < self.history.len()).then_some(at + 1);
                    self.input = self.history_at.map(|at| self.history[at].clone()).unwrap_or_default();
                }
            }
            submit |= ui.button("Run").clicked();
            if ui.button("Clear").clicked() {
                self.console.clear();
            }
        });
        let command = self.input.trim().to_owned();
        if submit && !command.is_empty() {
            self.history.retain(|previous| *previous != command);
            self.history.push(command.clone());
            self.history_at = None;
            self.input.clear();
            self.run_console(command);
        }
    }

    fn events_tool(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.paused, "Pause");
            if ui.button("Clear").clicked() {
                self.records.clear();
                self.record = None;
            }
            ui.add(egui::TextEdit::singleline(&mut self.filter).desired_width(200.0).hint_text("filter"));
            ui.checkbox(&mut self.show_client, "From players");
            ui.checkbox(&mut self.show_server, "To players");
            ui.checkbox(&mut self.show_other, "Other");
        });
        let filter = self.filter.to_lowercase();
        let shown: Vec<usize> = self.records.iter().enumerate().filter(|(_, record)| {
            let kind = match record.event.as_str() {
                "client-event" => self.show_client,
                "sent-event" => self.show_server,
                _ => self.show_other,
            };
            kind && (filter.is_empty() || record.text.contains(&filter))
        }).map(|(index, _)| index).collect();
        let details = if self.record.is_some() { 200.0 } else { 0.0 };
        let row_height = ui.text_style_height(&egui::TextStyle::Monospace) + 4.0;
        let names = &self.names;
        egui::ScrollArea::vertical().id_salt("records").stick_to_bottom(true).auto_shrink([false, false])
            .max_height(ui.available_height() - details).show_rows(ui, row_height, shown.len(), |ui, rows| {
                for &index in &shown[rows] {
                    let record = &self.records[index];
                    let who = record.conn.map_or_else(String::new, |conn| names.get(&conn).cloned().unwrap_or_else(|| conn.to_string()));
                    let line = format!("{}  {:<16}  {:<13}  {}", record.time, who, record.event, record.summary);
                    let row = egui::Button::selectable(self.record == Some(index), RichText::new(line).monospace()).truncate();
                    if ui.add(row).clicked() {
                        self.record = Some(index);
                    }
                }
            });
        if let Some(record) = self.record.and_then(|index| self.records.get(index)) {
            ui.separator();
            egui::ScrollArea::vertical().id_salt("record").auto_shrink([false, false]).show(ui, |ui| {
                ui.add(egui::Label::new(RichText::new(serde_json::to_string_pretty(&record.value).expect("JSON")).monospace()).wrap());
            });
        }
    }

    fn packets_tool(&mut self, ui: &mut egui::Ui) {
        let build = self.selected.and_then(|id| self.builds.get(self.session_builds.get(&id)?));
        let events: Vec<(String, u16)> = build.map(|build| build.events.iter().map(|(name, &d)| (name.clone(), d)).collect()).unwrap_or_default();
        let schema = build.and_then(|build| build.schemas.get(&build.delimiter(&self.event)?).cloned());
        egui::Grid::new("packet").num_columns(2).spacing([16.0, 8.0]).show(ui, |ui| {
            ui.label("Session");
            ui.add(egui::TextEdit::singleline(&mut self.target).desired_width(160.0).hint_text("session ID or all"));
            ui.end_row();
            ui.label("Event");
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut self.event).desired_width(200.0).hint_text("name or delimiter"));
                egui::ComboBox::from_id_salt("events").selected_text("choose").height(400.0).show_ui(ui, |ui| {
                    for (name, delimiter) in &events {
                        ui.selectable_value(&mut self.event, name.clone(), format!("{name} ({delimiter})"));
                    }
                });
            });
            ui.end_row();
        });
        if let Some(schema) = schema {
            ui.add(egui::Label::new(RichText::new(schema).monospace().small().weak()).wrap());
        } else if build.is_none() {
            ui.label(RichText::new("Select a session on the Sessions page to list its build's events.").weak());
        }
        let mut remove = None;
        egui::Grid::new("fields").num_columns(3).show(ui, |ui| {
            for (index, (kind, value)) in self.fields.iter_mut().enumerate() {
                egui::ComboBox::from_id_salt(("kind", index)).width(70.0).selected_text(FIELD_KINDS[*kind]).show_ui(ui, |ui| {
                    for (option, name) in FIELD_KINDS.iter().enumerate() {
                        ui.selectable_value(kind, option, *name);
                    }
                });
                ui.add(egui::TextEdit::singleline(value).desired_width(320.0).font(egui::TextStyle::Monospace));
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
                ui.end_row();
            }
        });
        if let Some(index) = remove {
            self.fields.remove(index);
        }
        let target = self.target.trim().to_owned();
        ui.horizontal(|ui| {
            if ui.button("Add field").clicked() {
                self.fields.push((2, String::new()));
            }
            let fields: Vec<String> = self.fields.iter().map(|(kind, value)| format!("{}:{}", FIELD_KINDS[*kind], value.trim())).collect();
            let command = format!("ev {target} {} {}", self.event.trim(), fields.join(" ")).trim_end().to_owned();
            if ui.add_enabled(!target.is_empty(), egui::Button::new("Send")).clicked() {
                self.run_console(command);
                self.tool = Tool::Console;
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label("Raw frames (hex)");
            ui.add(egui::TextEdit::singleline(&mut self.raw).desired_width(360.0).font(egui::TextStyle::Monospace));
            if ui.add_enabled(!target.is_empty() && !self.raw.trim().is_empty(), egui::Button::new("Send raw")).clicked() {
                let command = format!("raw {target} {}", self.raw.trim());
                self.run_console(command);
                self.tool = Tool::Console;
            }
        });
    }

    fn output_tool(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(format!("Server folder: {}", self.server.display()));
            if ui.button("Open logs folder").clicked() {
                let _ = std::process::Command::new("explorer").arg(self.server.join("logs")).spawn();
            }
        });
        let lines = self.services.output.lock().expect("service output").iter().cloned().collect::<Vec<_>>();
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
            if lines.is_empty() {
                ui.label(RichText::new("Output appears here when the panel starts the server.").weak());
            }
            for line in lines {
                ui.monospace(line);
            }
        });
    }

    fn file_tool(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.button("Reload").clicked() {
                self.load_settings();
            }
            if let Ok(settings) = &self.settings
                && ui.button("Save").clicked()
            {
                self.settings_note = settings.save().map_or_else(|error| error, |()| "Saved.".into());
                self.load_settings();
            }
            ui.label(&self.settings_note);
        });
        let settings = match &mut self.settings {
            Ok(settings) => settings,
            Err(error) => {
                ui.colored_label(RED, error.as_str());
                return;
            }
        };
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("ini").num_columns(2).striped(true).show(ui, |ui| {
                for line in &mut settings.lines {
                    match line {
                        Line::Section(name) => {
                            ui.label(RichText::new(format!("[{name}]")).strong());
                            ui.end_row();
                        }
                        Line::Entry { key, value, help } => {
                            let label = ui.label(key.as_str());
                            if !help.is_empty() {
                                label.on_hover_text(help.as_str());
                            }
                            ui.add(egui::TextEdit::singleline(value).desired_width(320.0));
                            ui.end_row();
                        }
                        Line::Other(_) => {}
                    }
                }
            });
        });
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.receive();
        self.finish_installs();
        self.services.poll();
        if self.restart && !self.services.running() {
            self.restart = false;
            self.start(ctx);
        }
        self.poll();
        ctx.request_repaint_after(POLL);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::Panel::left("navigation").resizable(false).exact_size(190.0).show(ui, |ui| self.navigation(ui));
        egui::CentralPanel::default_margins().show(ui, |ui| match self.page {
            Page::Overview => { egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| self.overview(ui)); }
            Page::Matches => {
                let players: Vec<(String, u64)> = self.sessions.iter().filter(|session| session.world == "match")
                    .map(|session| (session.profile.clone(), session.id)).collect();
                let discord = self.players.iter().flatten()
                    .filter_map(|player| Some((player["id"].as_str()?.to_owned(), player["discordId"].as_str()?.to_owned()))).collect();
                if let Some(pick) = self.matches.show(ui, &self.admin, &players, &discord) {
                    self.show_player(pick.profile);
                    self.confirm_player = pick.ban.then_some("ban");
                    self.player_search.clear();
                    self.player_filter = PlayerFilter::All;
                    self.page = Page::Players;
                }
            }
            Page::Workers => self.workers_page(ui),
            Page::Sessions => self.sessions_page(ui),
            Page::Players => self.players_page(ui),
            Page::Rewards => self.rewards.show(ui, &self.admin),
            Page::Settings => self.settings_page(ui),
            Page::DataPacks => self.data_packs_page(ui),
            Page::Developer => self.developer_page(ui),
            Page::Advanced => self.advanced(ui),
        });
    }
}

/// What most servers change: access, reachability, Practice and unlocks.
fn general_settings(ui: &mut egui::Ui, form: &mut Form, builds: &BTreeMap<String, Build>, store: &BTreeMap<String, usize>,
                    confirm: &mut Vec<String>, show_discord_secret: &mut bool) {
    card(ui, |ui| server_settings(ui, form, builds));
    if form.p2p_enabled { card(ui, |ui| peer_settings(ui, form)); }
    if form.mode == AuthMode::Discord { card(ui, |ui| discord_settings(ui, form, show_discord_secret)); }
    card(ui, |ui| network_settings(ui, form));
    card(ui, |ui| {
        match_settings(ui, form);
        ui.add_space(8.0);
        practice_settings(ui, form);
    });
    card(ui, |ui| unlock_settings(ui, form, store, confirm));
}

/// A titled two-column table of settings.
fn settings(ui: &mut egui::Ui, title: &str, id: &str, rows: impl FnOnce(&mut egui::Ui)) {
    ui.label(RichText::new(title).strong());
    settings_grid(ui, id, rows);
}

fn settings_grid(ui: &mut egui::Ui, id: &str, rows: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).spacing([24.0, 8.0]).show(ui, rows);
}

fn row<R>(ui: &mut egui::Ui, label: &str, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
    ui.label(label);
    let added = add(ui);
    ui.end_row();
    added
}

fn text_row(ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str) -> egui::Response {
    row(ui, label, |ui| ui.add(egui::TextEdit::singleline(value).desired_width(280.0).hint_text(hint)))
}

/// A choice between values and the names shown for them.
fn choice_row<T: PartialEq + Clone>(ui: &mut egui::Ui, label: &str, id: &str, value: &mut T, choices: &[(T, &str)]) -> egui::Response {
    row(ui, label, |ui| egui::ComboBox::from_id_salt(id).width(200.0)
        .selected_text(choices.iter().find(|(choice, _)| choice == value).map_or("", |(_, name)| name))
        .show_ui(ui, |ui| {
            for (choice, name) in choices { ui.selectable_value(value, choice.clone(), *name); }
        }).response)
}

fn server_settings(ui: &mut egui::Ui, form: &mut Form, builds: &BTreeMap<String, Build>) {
    settings(ui, "Server", "server", |ui| {
        row(ui, "Name", |ui| ui.add(egui::TextEdit::singleline(&mut form.name).desired_width(280.0)));
        row(ui, "Access", |ui| ui.vertical(|ui| {
            ui.radio_value(&mut form.mode, AuthMode::Open, "Free profiles")
                .on_hover_text("Players choose a name in the launcher. No password.");
            ui.radio_value(&mut form.mode, AuthMode::Accounts, "Accounts")
                .on_hover_text("Players sign in with a username and password.");
            if form.mode == AuthMode::Accounts {
                ui.checkbox(&mut form.registration, "Players can create accounts in the launcher");
            }
            ui.radio_value(&mut form.mode, AuthMode::Discord, "Discord")
                .on_hover_text("Players sign in with Discord OAuth2 and must belong to your Discord server (and optional role).");
        }));
        row(ui, "Seasons", |ui| ui.horizontal(|ui| {
            for (folder, allowed) in form.seasons.iter_mut() {
                ui.checkbox(allowed, builds[folder].season.as_str());
            }
        }));
        row(ui, "Player limit", |ui| ui.horizontal(|ui| {
            ui.checkbox(&mut form.player_limit_enabled, "Enable limit");
            if form.player_limit_enabled {
                ui.add(egui::DragValue::new(&mut form.max_players).range(0..=10000));
                let hint = if form.max_players == 0 {
                    "maintenance mode (0 players — only queue bypass roles can join)"
                } else {
                    "extra players wait in the launcher queue"
                };
                ui.label(RichText::new(hint).weak());
            } else {
                ui.label(RichText::new("unlimited (no queue)").weak());
            }
        }));
        row(ui, "Hosting mode", |ui| ui.vertical(|ui| {
            ui.checkbox(&mut form.dedicated_enabled, "Dedicated server")
                .on_hover_text("This server runs menus, Practice worlds and dedicated matches locally.");
            ui.checkbox(&mut form.p2p_enabled, "Peer-to-peer (player-hosted)")
                .on_hover_text("Players' PCs can host menus, Practice and matches; this server handles sign-in, matchmaking, relay and progression.");
            if form.dedicated_enabled && form.p2p_enabled {
                ui.label(RichText::new("Hybrid mode: both run simultaneously and either can be toggled live without restart.").weak());
            }
        }));
    });
}

fn peer_settings(ui: &mut egui::Ui, form: &mut Form) {
    ui.label(RichText::new("Peer-to-peer").strong());
    ui.label(RichText::new("TCP + UDP on Peer port and UDP on Peer port + 1 must be reachable from players.").weak());
    settings_grid(ui, "p2p-settings", |ui| {
        row(ui, "Peer port", |ui| ui.add(egui::DragValue::new(&mut form.peer_port).range(1..=65534)));
        row(ui, "Relay", |ui| ui.checkbox(&mut form.peer_relay, "Relay players who cannot connect directly"));
        if form.peer_relay {
            row(ui, "Max relayed players", |ui| ui.add(egui::DragValue::new(&mut form.peer_max_relayed).range(0..=10000)));
            row(ui, "Relay limit per player", |ui| ui.add(egui::DragValue::new(&mut form.peer_relay_kbit).range(64..=100000).suffix(" kbit/s")));
        }
        text_row(ui, "STUN servers (optional)", &mut form.peer_stun_servers, "host:port, host:port")
            .on_hover_text("Comma-separated STUN servers when this server is behind NAT or a tunnel.");
        row(ui, "Login binding", |ui| ui.checkbox(&mut form.peer_bind_logins, "Bind logins to client IP address"))
            .on_hover_text("Recommended unless players' IP addresses change mid-session.");
    });
}

fn discord_settings(ui: &mut egui::Ui, form: &mut Form, show_secret: &mut bool) {
    ui.label(RichText::new("Discord OAuth2").strong());
    ui.label(RichText::new("No bot token is needed; OAuth2 uses the 'identify' and 'guilds.members.read' scopes.").weak());
    settings_grid(ui, "discord-auth", |ui| {
        text_row(ui, "Client ID", &mut form.discord_client_id, "Discord application client ID");
        row(ui, "Client secret", |ui| ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut form.discord_client_secret).desired_width(240.0)
                .password(!*show_secret).hint_text("Discord OAuth2 client secret"));
            if ui.button(if *show_secret { "Hide" } else { "Show" }).clicked() { *show_secret = !*show_secret; }
        }));
        text_row(ui, "Server (Guild) ID", &mut form.discord_guild_id, "17-22 digit Discord server ID");
        text_row(ui, "Role IDs (optional)", &mut form.discord_role_ids, "Comma-separated; empty = any member")
            .on_hover_text("Players must hold at least one of these Discord roles. Leave empty to allow any member of the Discord server.");
        text_row(ui, "Queue bypass role IDs (optional)", &mut form.discord_queue_bypass_role_ids, "Comma-separated; e.g. Owner, Co-Owner")
            .on_hover_text("Verified live against Discord: players with one of these roles bypass the MaxPlayers queue.");
        text_row(ui, "Redirect URI", &mut form.discord_redirect_uri, "http://127.0.0.1:48291/callback")
            .on_hover_text("Exact OAuth2 Redirect URI registered in your Discord application.");
        row(ui, "Max username changes", |ui| ui.add(egui::DragValue::new(&mut form.discord_max_username_changes).range(0..=100)))
            .on_hover_text("How many times a player may change their BattleCat username (0 disables changes).");
    });
}

fn network_settings(ui: &mut egui::Ui, form: &mut Form) {
    settings(ui, "Network", "network", |ui| {
        let mut open = form.listen_address != "127.0.0.1";
        if row(ui, "Players from other computers", |ui| ui.checkbox(&mut open, "Allow")).changed() {
            form.listen_address = if open { "0.0.0.0" } else { "127.0.0.1" }.into();
        }
        text_row(ui, "Public address", &mut form.public_address, "IP address or host name players reach");
        text_row(ui, "HTTPS address (optional)", &mut form.public_url, "https://example.org");
        text_row(ui, "Discord link (optional)", &mut form.discord_url, "https://discord.gg/...");
        text_row(ui, "GitHub link (optional)", &mut form.github_url, "https://github.com/...");
    });
}

fn match_settings(ui: &mut egui::Ui, form: &mut Form) {
    settings(ui, "Matches", "match-host-settings", |ui| {
        row(ui, "Waiting lobby lifetime", |ui| ui.add(egui::DragValue::new(&mut form.lobby_minutes).range(1..=1440).suffix(" min")));
        row(ui, "Map voting", |ui| ui.add(egui::DragValue::new(&mut form.voting_seconds).range(5..=120).suffix(" s")));
        row(ui, "Player wait", |ui| ui.add(egui::DragValue::new(&mut form.player_wait_seconds).range(2..=120).suffix(" s")))
            .on_hover_text("Seconds a lobby waits for more players before its map vote; a full lobby votes after 2 seconds.");
        choice_row(ui, "Bots", "bots", &mut form.bots, &["Off", "Random", "Weak", "Medium", "Strong"].map(|name| (name.to_owned(), name)))
            .on_hover_text("Bots fill the open slots of Season 3 matches (Random mixes difficulties with at most one Strong bot per team). A match then starts with a single player.");
        row(ui, "Lag compensation", |ui| ui.checkbox(&mut form.lag_compensation, "Rewind player poses by latency"))
            .on_hover_text("Rewinds victim positions and stances using measured latency for hit, teammate passthrough and melee checks.");
        choice_row(ui, "Impossible player hits", "hit checks", &mut form.log_hit_checks,
            &[(false, "Refuse their damage"), (true, "Count, only log them")])
            .on_hover_text("Hits off their shot, through walls, from behind cover or rewound past 300 ms of lag, \
                in matches and Practice.");
    });
}

fn practice_settings(ui: &mut egui::Ui, form: &mut Form) {
    settings(ui, "Practice", "practice", |ui| {
        row(ui, "Session length", |ui| ui.add(egui::DragValue::new(&mut form.session_minutes).range(1..=1440).suffix(" min")));
        choice_row(ui, "Loadout changes apply", "loadout change", &mut form.change_on_respawn,
            &[(false, "Immediately"), (true, "At the next respawn")]);
        row(ui, "Players per world", |ui| ui.add(egui::DragValue::new(&mut form.practice_players).range(1..=64)))
            .on_hover_text("1 keeps every player alone in Practice. More lets that many players into the same world, \
                which serves as a multiplayer test world.");
        choice_row(ui, "Zombie horde", "zombie horde", &mut form.zombie_horde,
            &[("Off", "Off"), ("RabbidHunt", "After the Rabbid hunt"), ("Ready", "Ready at once")].map(|(key, name)| (key.to_owned(), name)))
            .on_hover_text("The unreleased Season 3 easter egg in the Practice Zone. Its buttons start the zombie \
                waves; with the Rabbid hunt they work only after a player shot the nine Rabbids.");
    });
}

fn unlock_settings(ui: &mut egui::Ui, form: &mut Form, store: &BTreeMap<String, usize>, confirm: &mut Vec<String>) {
    ui.label(RichText::new("Unlocked for every player").strong());
    ui.colored_label(YELLOW, "Every player on this server owns all items of a checked category. To give items to single players, use the Players page.");
    ui.horizontal(|ui| {
        if ui.button("Unlock all for everyone").clicked() {
            *confirm = form.unlocks.iter().filter(|(_, unlocked)| !**unlocked).map(|(category, _)| category.clone()).collect();
        }
        if ui.button("Lock all").clicked() {
            form.unlocks.values_mut().for_each(|value| *value = false);
            confirm.clear();
        }
    });
    egui::Grid::new("unlocks").num_columns(3).spacing([24.0, 6.0]).show(ui, |ui| {
        for (index, (category, unlocked)) in form.unlocks.iter_mut().enumerate() {
            if ui.checkbox(unlocked, format!("{} ({})", words(category), store[category])).changed() {
                confirm.retain(|pending| pending != category);
            }
            if index % 3 == 2 {
                ui.end_row();
            }
        }
    });
    if !confirm.is_empty() {
        let names: Vec<String> = confirm.iter().map(|category| words(category)).collect();
        ui.label(format!("Every player will own all items of: {}. Unlock for everyone?", names.join(", ")));
        ui.horizontal(|ui| {
            if ui.button(RichText::new("Unlock for everyone").color(YELLOW)).clicked() {
                for category in confirm.drain(..) {
                    form.unlocks.insert(category, true);
                }
            } else if ui.button("Cancel").clicked() {
                confirm.clear();
            }
        });
    }
}

/// Limits, ports, files and diagnostics; the defaults suit most servers.
fn advanced_settings(ui: &mut egui::Ui, form: &mut Form) {
    ui.label(RichText::new("The defaults suit most servers.").weak());
    ui.add_space(4.0);
    card(ui, |ui| {
        ui.label(RichText::new("Limits").strong());
        egui::Grid::new("limits").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
            ui.label("Maximum connections");
            ui.add(egui::DragValue::new(&mut form.max_connections).range(8..=10_000));
            ui.end_row();
            ui.label("Running worlds at most");
            ui.add(egui::DragValue::new(&mut form.max_worlds).range(1..=100_000))
                .on_hover_text("Main menus, Practice ranges and matches one game-server process hosts at once. Joins beyond it are refused.");
            ui.end_row();
            ui.label("Tick rate");
            ui.add(egui::DragValue::new(&mut form.tick_rate).range(1..=128).suffix(" ticks/s"));
            ui.end_row();
            ui.label("Sign-ins expire after");
            let mut hours = f64::from(form.session_seconds) / 3600.0;
            if ui.add(egui::DragValue::new(&mut hours).range(1.0 / 60.0..=168.0).max_decimals(2).suffix(" h unused"))
                .on_hover_text("A launcher session ends when it was not used for this long.").changed() {
                form.session_seconds = (hours * 3600.0).round() as u32;
            }
            ui.end_row();
            ui.label("Largest request");
            ui.add(egui::DragValue::new(&mut form.max_body_bytes).range(1..=16_777_216).speed(1024.0).suffix(" bytes"));
            ui.end_row();
            ui.label("IP rate limit");
            ui.checkbox(&mut form.ip_rate_limit, "Limit login attempts per client IP")
                .on_hover_text("Disable when running behind a NAT or WireGuard tunnel where every player shares one source IP (per-account limits still apply).");
            ui.end_row();
        });
    });
    card(ui, |ui| {
        ui.label(RichText::new("Ports and addresses").strong());
        egui::Grid::new("ports").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.label("Listen address");
            ui.add(egui::TextEdit::singleline(&mut form.listen_address).desired_width(160.0));
            ui.end_row();
            for (key, port) in form.ports.iter_mut() {
                ui.label(format!("{} port", words(key.trim_end_matches("Port"))));
                ui.add(egui::DragValue::new(port).range(1..=65_535));
                ui.end_row();
            }
            ui.label("WebSocket address");
            ui.add(egui::TextEdit::singleline(&mut form.public_websocket_url).desired_width(280.0)
                .hint_text("Empty: HTTPS host with WebSocketPort"));
            ui.end_row();
        });
    });
    card(ui, |ui| {
        ui.label(RichText::new("Files").strong());
        ui.label(RichText::new("Folders are relative to the server folder, the certificate files to the certificate folder.").weak());
        egui::Grid::new("files").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.label("Account data");
            ui.add(egui::TextEdit::singleline(&mut form.data_directory).desired_width(280.0))
                .on_hover_text("The backend and proxy share this account database.");
            ui.end_row();
            ui.label("Logs");
            ui.add(egui::TextEdit::singleline(&mut form.log_directory).desired_width(280.0));
            ui.end_row();
            ui.label("Certificate folder");
            ui.add(egui::TextEdit::singleline(&mut form.certificate_directory).desired_width(280.0));
            ui.end_row();
            ui.label("Certificate");
            ui.add(egui::TextEdit::singleline(&mut form.certificate).desired_width(280.0));
            ui.end_row();
            ui.label("Private key");
            ui.add(egui::TextEdit::singleline(&mut form.private_key).desired_width(280.0));
            ui.end_row();
        });
    });
    card(ui, |ui| {
        ui.label(RichText::new("Logging").strong());
        egui::Grid::new("logging").num_columns(2).spacing([24.0, 8.0]).show(ui, |ui| {
            ui.label("Backend level");
            egui::ComboBox::from_id_salt("log level").selected_text(form.log_level.as_str()).show_ui(ui, |ui| {
                for level in LOG_LEVELS {
                    ui.selectable_value(&mut form.log_level, level.to_owned(), level);
                }
            });
            ui.end_row();
            ui.label("Backend requests");
            ui.horizontal(|ui| {
                ui.checkbox(&mut form.request_bodies, "Request bodies");
                ui.checkbox(&mut form.response_bodies, "Response bodies");
            });
            ui.end_row();
            ui.label("Proxy");
            ui.checkbox(&mut form.proxy_capture, "Record the decrypted traffic of each connection");
            ui.end_row();
            ui.label("Game server trace");
            ui.add(egui::TextEdit::singleline(&mut form.game_server_trace).desired_width(280.0).hint_text("quinn_proto=trace"));
            ui.end_row();
            ui.label("Netcode debug");
            ui.checkbox(&mut form.netcode_debug, "Log lag-compensation and input-timing telemetry")
                .on_hover_text("Writes netcode-shot, netcode-melee, netcode-sample and netcode-relay-spike events to gameserver.ndjson.");
            ui.end_row();
        });
    });
    card(ui, |ui| {
        ui.label(RichText::new("Protocol reconstruction").strong());
        egui::Grid::new("reconstruction").num_columns(2).spacing([24.0, 6.0]).show(ui, |ui| {
            ui.label("Response delay");
            ui.add(egui::DragValue::new(&mut form.response_latency_ms).range(0..=5000).suffix(" ms"))
                .on_hover_text("The game needs a small delay on its first requests during startup.");
            ui.end_row();
            ui.label("Unimplemented routes");
            ui.horizontal(|ui| {
                ui.checkbox(&mut form.discovery_mode, "Answer with status");
                ui.add_enabled(form.discovery_mode, egui::DragValue::new(&mut form.discovery_status).range(100..=599));
            });
            ui.end_row();
        });
    });
}

/// Whether a lowercase search finds a player by name, Discord ID or profile ID.
fn found_by(player: &Value, query: &str) -> bool {
    ["name", "discordId", "id"].iter().any(|key| player[key].as_str().is_some_and(|text| text.to_lowercase().contains(query)))
}

fn matches_by_instance_default_open(filtered_count: usize) -> bool {
    filtered_count <= 24
}

fn world_name(world: &str) -> &str {
    match world { "menu" => "Main menu", "practice" => "Practice", "match" => "Match", other => other }
}

/// Minutes and seconds, as the field shows a time left.
pub(crate) fn minutes_seconds(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// A time left from one second to a day, typed and shown as minutes:seconds (a plain number means minutes).
pub(crate) fn time_left_field(ui: &mut egui::Ui, seconds: &mut u32) {
    ui.add(egui::DragValue::new(seconds).range(1..=86_400).speed(1.0)
        .custom_formatter(|value, _| minutes_seconds(value as u32))
        .custom_parser(|text| match text.trim().split_once(':') {
            Some((minutes, seconds)) => Some(minutes.trim().parse::<f64>().ok()? * 60. + seconds.trim().parse::<f64>().ok()?),
            None => Some(text.trim().parse::<f64>().ok()? * 60.),
        }))
        .on_hover_text("Minutes:seconds, for example 0:10 for ten seconds.");
}

/// What the game server refused from this player, shots beyond the weapon's cadence and implausible movement,
/// and the player hits that failed its checks (refused unless [AntiCheat] HitChecks=Log).
fn anti_cheat(ui: &mut egui::Ui, counts: &Value) {
    let count = |key: &str| counts[key].as_u64().unwrap_or(0);
    let hits: Vec<String> = counts["rejectedHits"].as_object().map(|reasons| reasons.iter()
        .map(|(reason, count)| format!("{count} {}", reason.replace('-', " "))).collect()).unwrap_or_default();
    let (cadence, moves) = (count("shotsOverCadence"), count("implausibleMoves"));
    if cadence == 0 && moves == 0 && hits.is_empty() {
        ui.label(RichText::new("Anti-cheat: nothing flagged").weak());
        return;
    }
    ui.colored_label(RED, format!("Anti-cheat refused {cadence} shots over the fire rate and {moves} implausible moves{}",
        if hits.is_empty() { String::new() } else { format!("; hits failing the checks: {}", hits.join(", ")) }));
}

fn team_controls(ui: &mut egui::Ui, id: u64, name: &str, state: Option<&Value>, commands: &mut Vec<(String, String)>) {
    let current = state.and_then(|state| state["team"].as_str());
    ui.horizontal_wrapped(|ui| {
        ui.label("Team");
        for (team, label) in [("alpha", "Alpha"), ("bravo", "Bravo"), ("none", "No team")] {
            let selected = state.is_some() && current.unwrap_or("none") == team;
            if ui.selectable_label(selected, label).on_hover_text("Assigns the team and synchronizes all players in this world.").clicked() {
                commands.push((format!("team {id} {team}"), format!("Set {name}'s team to {label}")));
            }
        }
        if ui.button("Sync teams").on_hover_text("Resends the current teams and teammate lists to everyone in this world.").clicked() {
            commands.push((format!("teamsync {id}"), format!("Synchronized teams in {name}'s world")));
        }
    });
}

fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::group(ui.style()).inner_margin(12.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add_contents(ui);
    });
    ui.add_space(8.0);
}

/// Running worlds against the limit, the tick rate and the busiest world's load.
fn worlds(worlds: &Value) -> String {
    let running = worlds["running"].as_array().map_or(&[][..], Vec::as_slice);
    let busiest = running.iter().filter_map(|world| world["loadPercent"].as_f64()).fold(0.0, f64::max);
    let slowest = running.iter().filter_map(|world| world["slowestTickMicros"].as_u64()).max().unwrap_or(0);
    format!("{} of {}, {} ticks/s, busiest {busiest:.1} %, slowest tick {:.2} ms", running.len(), worlds["limit"],
        worlds["tickRate"], slowest as f64 / 1000.0)
}

/// A status light, drawn instead of a glyph the default fonts may lack.
fn dot(ui: &mut egui::Ui, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(12.0, 12.0), egui::Sense::hover());
    ui.painter().circle_filled(rect.center(), 5.0, color);
}

/// "WeaponSkins" -> "Weapon skins".
pub(crate) fn words(name: &str) -> String {
    let mut text = String::new();
    for (index, letter) in name.chars().enumerate() {
        if index > 0 && letter.is_uppercase() {
            text.push(' ');
            text.extend(letter.to_lowercase());
        } else {
            text.push(letter);
        }
    }
    text
}

/// When a player's chat ban ends, in Unix seconds; 0 without one. Older servers do not send it.
fn chat_banned_until(player: &Value) -> u64 {
    player["chatBannedUntil"].as_u64().unwrap_or(0)
}

/// What is left of a chat ban; one "until lifted" ends in the year 9999.
fn chat_ban_left(seconds: u64) -> String {
    match seconds {
        0..3600 => format!("{} min left", seconds.div_ceil(60)),
        3600..172_800 => format!("{} h left", seconds.div_ceil(3600)),
        172_800..1_000_000_000 => format!("{} days left", seconds.div_ceil(86_400)),
        _ => "until lifted".to_owned(),
    }
}

/// A player's chat messages and their chat ban.
fn chat_card(ui: &mut egui::Ui, id: &str, name: &str, banned_until: u64, chat: &Result<Value, String>, commands: &mut Vec<(String, String)>) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("Chat of {name}"));
        if banned_until > 0 {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).expect("a clock after 1970").as_secs();
            ui.colored_label(RED, format!("Banned from chat, {}", chat_ban_left(banned_until.saturating_sub(now))));
            if ui.button("Lift chat ban").clicked() { commands.push((format!("chat-unban {id}"), format!("Lifted the chat ban of {name}"))); }
        } else {
            ui.label("Ban from chat for:");
            for (label, hours) in [("1 hour", 1), ("24 hours", 24), ("7 days", 168), ("Until lifted", 0)] {
                if ui.button(RichText::new(label).color(RED)).on_hover_text("Applies at once, in the current match too. They can still play and read chat.").clicked() {
                    commands.push((format!("chat-ban {id} {hours}"), format!("Banned {name} from chat ({})", label.to_lowercase())));
                }
            }
        }
    });
    ui.add_space(4.0);
    let chat = match chat {
        Ok(chat) => chat,
        Err(error) => { ui.colored_label(RED, format!("No chat log: {error}")); return; }
    };
    let Some(messages) = chat["messages"].as_array() else { ui.label(RichText::new("Loading...").weak()); return; };
    if messages.is_empty() {
        ui.label(RichText::new(format!("No messages in the last {} hours.", chat["hours"])).weak());
        return;
    }
    egui::ScrollArea::both().id_salt("player_chat").max_height(240.0).auto_shrink([false, true]).stick_to_bottom(true).show(ui, |ui| {
        egui::Grid::new("player chat").num_columns(3).spacing([12.0, 4.0]).show(ui, |ui| {
            for message in messages {
                let text = |key: &str| message[key].as_str().unwrap_or("");
                ui.label(RichText::new(text("utc").get(5..16).unwrap_or("").replace('T', " ")).weak())
                    .on_hover_text(format!("UTC, match {}", text("match")));
                ui.label(RichText::new(text("channel")).weak());
                if message["blocked"].as_bool() == Some(true) {
                    ui.colored_label(RED, format!("{}  [blocked]", text("text")));
                } else {
                    ui.label(text("text"));
                }
                ui.end_row();
            }
        });
    });
}

fn duration(seconds: u64) -> String {
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
}

fn clock() -> String {
    #[cfg(windows)]
    let (hour, minute, second) = {
        #[repr(C)]
        #[derive(Default)]
        struct SystemTime {
            year: u16,
            month: u16,
            day_of_week: u16,
            day: u16,
            hour: u16,
            minute: u16,
            second: u16,
            milliseconds: u16,
        }
        unsafe extern "system" {
            fn GetLocalTime(time: *mut SystemTime);
        }
        let mut time = SystemTime::default();
        // SAFETY: GetLocalTime only writes the SYSTEMTIME it is given.
        unsafe { GetLocalTime(&mut time) };
        (time.hour, time.minute, time.second)
    };
    #[cfg(not(windows))]
    let (hour, minute, second) = {
        #[repr(C)]
        #[derive(Default)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            gmtoff: i64,
            zone: *const u8,
        }
        unsafe extern "C" {
            fn time(timer: *mut i64) -> i64;
            fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
        }
        let mut now = 0i64;
        let mut tm = Tm::default();
        // SAFETY: time/localtime_r only touch the buffers given to them.
        unsafe {
            time(&mut now);
            localtime_r(&now, &mut tm);
        }
        (tm.hour as u16, tm.min as u16, tm.sec as u16)
    };
    format!("{:02}:{:02}:{:02}", hour, minute, second)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_chat_ban_shows_what_is_left_of_it() {
        for (seconds, text) in [(30, "1 min left"), (3_601, "2 h left"), (604_800, "7 days left"), (252_000_000_000, "until lifted")] {
            assert_eq!(super::chat_ban_left(seconds), text);
        }
    }

    #[test]
    fn players_are_found_by_name_discord_id_and_profile_id() {
        let player = serde_json::json!({"id": "1f9d2ccc", "name": "Cyber", "discordId": "1078532135490699300"});
        for query in ["", "cyb", "1078532135490699300", "1f9d"] { assert!(super::found_by(&player, query), "{query}"); }
        assert!(!super::found_by(&player, "alpha"));
        assert!(!super::found_by(&serde_json::json!({"id": "1f9d2ccc", "name": "Cyber", "discordId": null}), "1078"));
    }
}
