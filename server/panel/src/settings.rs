//! Edits server.ini while preserving comments and order. config.cjs validates it at startup.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::data::Build;

pub enum Line {
    Section(String),
    Entry { key: String, value: String, help: String },
    Other(String),
}

pub struct Settings {
    pub path: PathBuf,
    pub lines: Vec<Line>,
    newline: &'static str,
}

impl Settings {
    pub fn load(server: &Path) -> Result<Self, String> {
        let path = server.join("server.ini");
        let text = fs::read_to_string(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Self { newline: if text.contains("\r\n") { "\r\n" } else { "\n" }, lines: parse(&text), path })
    }

    pub fn save(&self) -> Result<(), String> {
        fs::write(&self.path, render(&self.lines, self.newline)).map_err(|error| format!("{}: {error}", self.path.display()))
    }

    /// Keys are case-insensitive, as server/config.cjs reads them.
    pub fn get(&self, wanted: &str) -> Option<&str> {
        let mut playlist = false;
        for line in &self.lines {
            match line {
                Line::Section(name) => playlist = name.to_ascii_lowercase().starts_with("playlist "),
                Line::Entry { key, value, .. } if !playlist && key.eq_ignore_ascii_case(wanted) => return Some(value),
                _ => {}
            }
        }
        None
    }

    pub fn set(&mut self, section: &str, wanted: &str, new: String) {
        let mut playlist = false;
        for line in &mut self.lines {
            if let Line::Section(name) = line { playlist = name.to_ascii_lowercase().starts_with("playlist "); }
            if let Line::Entry { key, value, .. } = line
                && !playlist && key.eq_ignore_ascii_case(wanted)
            {
                *value = new;
                return;
            }
        }
        let entry = Line::Entry { key: wanted.to_owned(), value: new, help: String::new() };
        let header = self.lines.iter().position(|line| matches!(line, Line::Section(name) if name.eq_ignore_ascii_case(section)));
        match header {
            Some(header) => {
                let end = self.lines[header + 1..].iter().position(|line| matches!(line, Line::Section(_)))
                    .map_or(self.lines.len(), |offset| header + 1 + offset);
                self.lines.insert(end, entry);
            }
            None => {
                self.lines.push(Line::Section(section.to_owned()));
                self.lines.push(entry);
            }
        }
    }
}

fn parse(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut help = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if let Some(section) = line.strip_prefix('[').and_then(|line| line.strip_suffix(']')) {
            lines.push(Line::Section(section.to_owned()));
            help.clear();
        } else if let Some(comment) = line.strip_prefix(';').or_else(|| line.strip_prefix('#')) {
            help.push(comment.trim().to_owned());
            lines.push(Line::Other(raw.to_owned()));
        } else if let Some((key, value)) = line.split_once('=').filter(|(key, _)| !key.trim().is_empty()) {
            lines.push(Line::Entry { key: key.trim().to_owned(), value: value.trim().to_owned(), help: help.join(" ") });
            help.clear();
        } else {
            lines.push(Line::Other(raw.to_owned()));
            help.clear();
        }
    }
    lines
}

fn render(lines: &[Line], newline: &str) -> String {
    lines.iter().map(|line| match line {
        Line::Section(name) => format!("[{name}]{newline}"),
        Line::Entry { key, value, .. } => format!("{key}={value}{newline}"),
        Line::Other(text) => format!("{text}{newline}"),
    }).collect()
}

/// `[Server] Mode`: how players sign in to this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    Open,
    Accounts,
    Discord,
}

impl AuthMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Accounts => "accounts",
            Self::Discord => "discord",
        }
    }

    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "accounts" => Ok(Self::Accounts),
            "discord" => Ok(Self::Discord),
            other => Err(format!("server.ini: Mode={other} must be open, accounts or discord")),
        }
    }
}

/// The common settings as form fields. Missing keys show server/config.cjs's defaults.
#[derive(Clone, PartialEq)]
pub struct Form {
    pub name: String,
    pub mode: AuthMode,
    pub discord_client_id: String,
    pub discord_client_secret: String,
    pub discord_guild_id: String,
    pub discord_role_ids: String,
    pub discord_queue_bypass_role_ids: String,
    pub discord_redirect_uri: String,
    pub discord_max_username_changes: u32,
    pub seasons: BTreeMap<String, bool>,
    pub max_connections: u32,
    pub player_limit_enabled: bool,
    pub max_players: u32,
    pub dedicated_enabled: bool,
    pub listen_address: String,
    pub public_address: String,
    pub public_url: String,
    pub public_websocket_url: String,
    /// The page the in-game Ubisoft Connect button opens.
    pub discord_url: String,
    pub github_url: String,
    /// Port keys and values, in server.ini order.
    pub ports: Vec<(String, u16)>,
    pub registration: bool,
    pub ip_rate_limit: bool,
    /// How long an unused launcher session stays valid.
    pub session_seconds: u32,
    pub data_directory: String,
    pub max_body_bytes: u32,
    pub response_latency_ms: u32,
    /// The backend answers routes it does not implement yet.
    pub discovery_mode: bool,
    pub discovery_status: u16,
    pub certificate_directory: String,
    pub certificate: String,
    pub private_key: String,
    pub max_worlds: u32,
    pub tick_rate: u32,
    pub log_directory: String,
    pub log_level: String,
    pub request_bodies: bool,
    pub response_bodies: bool,
    pub proxy_capture: bool,
    pub game_server_trace: String,
    pub netcode_debug: bool,
    pub session_minutes: u32,
    pub change_on_respawn: bool,
    pub practice_players: u32,
    /// [Practice] ZombieHorde: Off, RabbidHunt or Ready.
    pub zombie_horde: String,
    /// [Practice] AbilityBots: bots stand in the "Abilities & Ultras" area.
    pub ability_bots: bool,
    /// Impossible player hits count and are only logged ([AntiCheat] HitChecks=Log).
    pub log_hit_checks: bool,
    pub lobby_minutes: u32,
    pub voting_seconds: u32,
    pub player_wait_seconds: u32,
    /// [Matches] Bots: Off, Weak, Medium, Strong or Random.
    pub bots: String,
    pub lag_compensation: bool,
    /// Store item category -> every player owns its items ([Unlocks]).
    pub unlocks: BTreeMap<String, bool>,
    pub unreleased_store_items: bool,
    /// `[PeerToPeer]`: player-hosted matches instead of dedicated game servers.
    pub p2p_enabled: bool,
    pub peer_port: u16,
    pub peer_relay: bool,
    pub peer_max_relayed: u32,
    pub peer_relay_kbit: u32,
    pub peer_stun_servers: String,
    pub peer_bind_logins: bool,
}

pub const LOG_LEVELS: [&str; 4] = ["debug", "info", "warn", "error"];

const PORTS: [(&str, u16); 5] = [("BackendPort", 443), ("WebSocketPort", 8443), ("KeyStorePort", 11000), ("ProxyListPort", 11001),
    ("ProxyPort", 11005)];

/// The server.ini key of a build's game-server port, as server/config.cjs names it.
fn port_key(folder: &str) -> String {
    let mut key: String = folder.chars().take(1).flat_map(char::to_uppercase).chain(folder.chars().skip(1)).collect();
    key.push_str("Port");
    key
}

impl Form {
    pub fn read(settings: &Settings, builds: &BTreeMap<String, Build>, categories: &BTreeMap<String, usize>) -> Result<Self, String> {
        let text = |key: &str, default: &str| settings.get(key).unwrap_or(default).to_owned();
        fn number<T: std::str::FromStr>(settings: &Settings, key: &str, default: T) -> Result<T, String> {
            match settings.get(key) {
                Some(value) => value.parse().map_err(|_| format!("server.ini: {key}={value} is not a valid number")),
                None => Ok(default),
            }
        }
        fn flag(settings: &Settings, key: &str, default: bool) -> Result<bool, String> {
            match settings.get(key).map(str::to_ascii_lowercase).as_deref() {
                None => Ok(default),
                Some("true" | "1") => Ok(true),
                Some("false" | "0") => Ok(false),
                Some(value) => Err(format!("server.ini: {key}={value} must be true or false")),
            }
        }
        let log_level = text("Level", "info");
        if !LOG_LEVELS.contains(&log_level.as_str()) {
            return Err(format!("server.ini: Level={log_level} must be debug, info, warn or error"));
        }
        let allowed = text("AllowedBuilds", "all");
        let allowed: Vec<&str> = allowed.split(',').map(str::trim).collect();
        let mut ports = Vec::new();
        for (key, default) in PORTS {
            ports.push((key.to_owned(), number(settings, key, default)?));
        }
        for (folder, build) in builds {
            let key = port_key(folder);
            ports.push((key.clone(), number(settings, &key, build.default_port)?));
        }
        let discord_max_username_changes = number(settings, "MaxUsernameChanges", 2u32)?;
        if discord_max_username_changes > 100 {
            return Err("server.ini: [Discord] MaxUsernameChanges must be from 0 to 100".to_owned());
        }
        Ok(Self {
            name: text("Name", "BattleCat"),
            mode: AuthMode::parse(&text("Mode", "open"))?,
            discord_client_id: text("ClientID", ""),
            discord_client_secret: text("ClientSecret", ""),
            discord_guild_id: text("GuildID", ""),
            discord_role_ids: text("RoleIDs", ""),
            discord_queue_bypass_role_ids: text("QueueBypassRoleIDs", ""),
            discord_redirect_uri: text("RedirectURI", "http://127.0.0.1:48291/callback"),
            discord_max_username_changes,
            seasons: builds.iter().map(|(folder, build)| (folder.clone(),
                allowed.contains(&"all") || allowed.contains(&build.app_build_id.as_str()))).collect(),
            max_connections: number(settings, "MaxConnections", 256)?,
            player_limit_enabled: number(settings, "MaxPlayers", -1i32)? >= 0,
            max_players: number(settings, "MaxPlayers", -1i32)?.max(0) as u32,
            dedicated_enabled: flag(settings, "DedicatedEnabled", true)?,
            listen_address: text("ListenAddress", "127.0.0.1"),
            public_address: text("PublicAddress", "127.0.0.1"),
            public_url: text("PublicBackendURL", ""),
            public_websocket_url: text("PublicWebSocketURL", ""),
            discord_url: text("DiscordURL", ""),
            github_url: text("GitHubURL", ""),
            ports,
            registration: flag(settings, "RegistrationEnabled", true)?,
            ip_rate_limit: flag(settings, "IpRateLimit", true)?,
            session_seconds: number(settings, "SessionSeconds", 86_400)?,
            data_directory: text("DataDirectory", "backend/data"),
            max_body_bytes: number(settings, "MaxBodyBytes", 1_048_576)?,
            response_latency_ms: number(settings, "ResponseLatencyMs", 250)?,
            discovery_mode: flag(settings, "DiscoveryMode", true)?,
            discovery_status: number(settings, "DiscoveryStatus", 200)?,
            certificate_directory: text("CertificateDirectory", "certs"),
            certificate: text("Certificate", "probe-server.pem"),
            private_key: text("PrivateKey", "probe-server-key.pem"),
            max_worlds: number(settings, "MaxWorlds", 256)?,
            tick_rate: number(settings, "TickRate", 30)?,
            log_directory: text("LogDirectory", "logs"),
            log_level,
            request_bodies: flag(settings, "RequestBodies", true)?,
            response_bodies: flag(settings, "ResponseBodies", true)?,
            proxy_capture: flag(settings, "ProxyCapture", false)?,
            game_server_trace: text("GameServerTrace", ""),
            netcode_debug: flag(settings, "NetcodeDebug", false)?,
            session_minutes: number(settings, "SessionMinutes", 60)?,
            change_on_respawn: text("LoadoutChange", "Immediate").eq_ignore_ascii_case("respawn"),
            practice_players: number(settings, "PlayersPerWorld", 1)?,
            zombie_horde: match text("ZombieHorde", "RabbidHunt").to_ascii_lowercase().as_str() {
                "off" => "Off", "ready" => "Ready", "rabbidhunt" => "RabbidHunt",
                _ => return Err("[Practice] ZombieHorde must be Off, RabbidHunt or Ready".to_owned()),
            }.to_owned(),
            ability_bots: flag(settings, "AbilityBots", true)?,
            log_hit_checks: text("HitChecks", "Block").eq_ignore_ascii_case("log"),
            voting_seconds: number(settings, "VotingSeconds", 25)?,
            player_wait_seconds: number(settings, "PlayerWaitSeconds", number(settings, "PostVoteWaitSeconds", 30)?)?,
            bots: match text("Bots", "Random").to_ascii_lowercase().as_str() {
                "off" => "Off", "weak" => "Weak", "medium" => "Medium", "strong" => "Strong", "random" => "Random",
                _ => return Err("[Matches] Bots must be Off, Weak, Medium, Strong or Random".to_owned()),
            }.to_owned(),
            lag_compensation: flag(settings, "LagCompensation", true)?,
            lobby_minutes: number(settings, "LobbyMinutes", 15)?,
            unlocks: categories.keys().map(|category| (category.clone(), text(category, "false").eq_ignore_ascii_case("true"))).collect(),
            unreleased_store_items: text("UnreleasedStoreItems", "false").eq_ignore_ascii_case("true"),
            p2p_enabled: flag(settings, "Enabled", false)?,
            peer_port: number(settings, "PeerPort", 11007u16)?,
            peer_relay: flag(settings, "Relay", true)?,
            peer_max_relayed: number(settings, "MaxRelayedPlayers", 32u32)?,
            peer_relay_kbit: number(settings, "RelayKbitPerPlayer", 1500u32)?,
            peer_stun_servers: text("StunServers", ""),
            peer_bind_logins: flag(settings, "BindLoginsToAddress", true)?,
        })
    }

    pub fn write(&self, settings: &mut Settings, builds: &BTreeMap<String, Build>) -> Result<(), String> {
        let chosen: Vec<&str> = self.seasons.iter().filter(|(_, allowed)| **allowed)
            .map(|(folder, _)| builds[folder].app_build_id.as_str()).collect();
        if chosen.is_empty() {
            return Err("Choose at least one season.".into());
        }
        if self.mode == AuthMode::Discord {
            let snowflake = |id: &str| (17..=22).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
            if self.discord_client_id.trim().is_empty() {
                return Err("[Discord] Client ID is required when Discord access is selected.".into());
            }
            if self.discord_client_secret.trim().is_empty() {
                return Err("[Discord] Client secret is required when Discord access is selected.".into());
            }
            if !snowflake(self.discord_guild_id.trim()) {
                return Err("[Discord] Server (Guild) ID must be a 17-22 digit Discord snowflake.".into());
            }
            for role in self.discord_role_ids.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !snowflake(role) {
                    return Err(format!("[Discord] Invalid role ID in Role IDs: {role}"));
                }
            }
            for role in self.discord_queue_bypass_role_ids.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                if !snowflake(role) {
                    return Err(format!("[Discord] Invalid role ID in Queue bypass role IDs: {role}"));
                }
            }
            let uri = self.discord_redirect_uri.trim();
            let valid_loopback = uri.strip_prefix("http://127.0.0.1:").is_some_and(|rest| {
                let port_end = rest.find('/').unwrap_or(rest.len());
                !rest[..port_end].is_empty() && rest[..port_end].bytes().all(|b| b.is_ascii_digit())
            });
            let valid_https = uri.starts_with("https://") && uri.len() > "https://".len();
            if (!valid_loopback && !valid_https) || uri.contains('@') || uri.contains('?') || uri.contains('#') {
                return Err("[Discord] Redirect URI must be http://127.0.0.1:<port>/<path> or an HTTPS URL without credentials or query.".into());
            }
        }
        if self.discord_max_username_changes > 100 {
            return Err("[Discord] Max username changes must be from 0 to 100.".into());
        }
        let allowed = if chosen.len() == builds.len() { "all".to_owned() } else { chosen.join(",") };
        settings.set("Server", "Name", self.name.trim().to_owned());
        settings.set("Server", "Mode", self.mode.as_str().to_owned());
        settings.set("Server", "AllowedBuilds", allowed);
        settings.set("Server", "MaxConnections", self.max_connections.to_string());
        let effective_max_players = if self.player_limit_enabled { self.max_players as i32 } else { -1 };
        settings.set("Server", "MaxPlayers", effective_max_players.to_string());
        settings.set("Server", "ListenAddress", self.listen_address.trim().to_owned());
        settings.set("Server", "PublicAddress", self.public_address.trim().to_owned());
        settings.set("Server", "PublicBackendURL", self.public_url.trim().to_owned());
        settings.set("Server", "PublicWebSocketURL", self.public_websocket_url.trim().to_owned());
        settings.set("Server", "DiscordURL", self.discord_url.trim().to_owned());
        settings.set("Server", "GitHubURL", self.github_url.trim().to_owned());
        for (key, port) in &self.ports {
            settings.set("Server", key, port.to_string());
        }
        settings.set("Discord", "ClientID", self.discord_client_id.trim().to_owned());
        settings.set("Discord", "ClientSecret", self.discord_client_secret.trim().to_owned());
        settings.set("Discord", "GuildID", self.discord_guild_id.trim().to_owned());
        settings.set("Discord", "RoleIDs", self.discord_role_ids.trim().to_owned());
        settings.set("Discord", "QueueBypassRoleIDs", self.discord_queue_bypass_role_ids.trim().to_owned());
        settings.set("Discord", "RedirectURI", self.discord_redirect_uri.trim().to_owned());
        settings.set("Discord", "MaxUsernameChanges", self.discord_max_username_changes.to_string());
        settings.set("Backend", "DataDirectory", self.data_directory.trim().to_owned());
        settings.set("Backend", "RegistrationEnabled", self.registration.to_string());
        settings.set("Backend", "IpRateLimit", self.ip_rate_limit.to_string());
        settings.set("Backend", "SessionSeconds", self.session_seconds.to_string());
        settings.set("Backend", "MaxBodyBytes", self.max_body_bytes.to_string());
        settings.set("Backend", "ResponseLatencyMs", self.response_latency_ms.to_string());
        settings.set("Backend", "DiscoveryMode", self.discovery_mode.to_string());
        settings.set("Backend", "DiscoveryStatus", self.discovery_status.to_string());
        settings.set("TLS", "CertificateDirectory", self.certificate_directory.trim().to_owned());
        settings.set("TLS", "Certificate", self.certificate.trim().to_owned());
        settings.set("TLS", "PrivateKey", self.private_key.trim().to_owned());
        settings.set("Logging", "LogDirectory", self.log_directory.trim().to_owned());
        settings.set("Logging", "Level", self.log_level.clone());
        settings.set("Logging", "RequestBodies", self.request_bodies.to_string());
        settings.set("Logging", "ResponseBodies", self.response_bodies.to_string());
        settings.set("Logging", "ProxyCapture", self.proxy_capture.to_string());
        settings.set("Logging", "GameServerTrace", self.game_server_trace.trim().to_owned());
        settings.set("Logging", "NetcodeDebug", self.netcode_debug.to_string());
        settings.set("Worlds", "MaxWorlds", self.max_worlds.to_string());
        settings.set("Worlds", "TickRate", self.tick_rate.to_string());
        settings.set("Practice", "SessionMinutes", self.session_minutes.to_string());
        settings.set("Practice", "LoadoutChange", if self.change_on_respawn { "Respawn" } else { "Immediate" }.to_owned());
        settings.set("Practice", "PlayersPerWorld", self.practice_players.to_string());
        settings.set("Practice", "ZombieHorde", self.zombie_horde.clone());
        settings.set("Practice", "AbilityBots", self.ability_bots.to_string());
        settings.set("AntiCheat", "HitChecks", if self.log_hit_checks { "Log" } else { "Block" }.to_owned());
        settings.set("Matches", "VotingSeconds", self.voting_seconds.to_string());
        settings.set("Matches", "PlayerWaitSeconds", self.player_wait_seconds.to_string());
        settings.set("Matches", "Bots", self.bots.clone());
        settings.set("Matches", "LagCompensation", self.lag_compensation.to_string());
        settings.set("Matches", "LobbyMinutes", self.lobby_minutes.to_string());
        for (category, unlocked) in &self.unlocks {
            settings.set("Unlocks", category, unlocked.to_string());
        }
        if !self.dedicated_enabled && !self.p2p_enabled {
            return Err("At least one hosting mode (Dedicated server or Peer-to-peer) must be enabled.".into());
        }
        if self.peer_port == 0 || self.peer_port == 65535 {
            return Err("[PeerToPeer] PeerPort must be from 1 to 65534 (leaves room for STUN port + 1).".into());
        }
        settings.set("Server", "DedicatedEnabled", self.dedicated_enabled.to_string());
        settings.set("PeerToPeer", "Enabled", self.p2p_enabled.to_string());
        settings.set("PeerToPeer", "PeerPort", self.peer_port.to_string());
        settings.set("PeerToPeer", "Relay", self.peer_relay.to_string());
        settings.set("PeerToPeer", "MaxRelayedPlayers", self.peer_max_relayed.to_string());
        settings.set("PeerToPeer", "RelayKbitPerPlayer", self.peer_relay_kbit.to_string());
        settings.set("PeerToPeer", "StunServers", self.peer_stun_servers.trim().to_owned());
        settings.set("PeerToPeer", "BindLoginsToAddress", self.peer_bind_logins.to_string());
        settings.set("Developer", "UnreleasedStoreItems", self.unreleased_store_items.to_string());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_and_order_survive_an_edit() {
        let text = "[Server]\r\nName=Revival\r\n; Seconds; 0 means none.\r\nSelectionSeconds=0\r\n\r\n[Practice]\r\n";
        let mut lines = parse(text);
        let Line::Entry { value, help, .. } = &mut lines[3] else { panic!("entry") };
        assert_eq!(help, "Seconds; 0 means none.");
        *value = "30".into();
        assert_eq!(render(&lines, "\r\n"), text.replace("SelectionSeconds=0", "SelectionSeconds=30"));
    }

    #[test]
    fn missing_settings_join_their_section() {
        let mut settings = Settings { path: PathBuf::new(), lines: parse("[Server]\nName=A\n\n[Practice]\nSessionMinutes=60\n"), newline: "\n" };
        settings.set("server", "mode", "open".into());
        settings.set("Practice", "SESSIONMINUTES", "30".into());
        settings.set("Extra", "Key", "1".into());
        assert_eq!(render(&settings.lines, "\n"), "[Server]\nName=A\n\nmode=open\n[Practice]\nSessionMinutes=30\n[Extra]\nKey=1\n");
    }

    #[test]
    fn the_repository_settings_fill_the_form_and_write_back_unchanged() {
        let server = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let data = crate::data::folder(server);
        let builds = crate::data::builds(&data).unwrap();
        let categories = crate::data::content(&data).unwrap().store;
        let mut settings = Settings::load(server).unwrap();
        let before = render(&settings.lines, settings.newline);
        let form = Form::read(&settings, &builds, &categories).unwrap();
        assert!(form.seasons.values().all(|allowed| *allowed));
        assert_eq!(form.unlocks.len(), categories.len());
        assert!(form.unlocks.values().all(|unlocked| !unlocked), "the repository unlocks nothing");
        assert!(!form.unreleased_store_items, "developer content is off in the repository");
        assert!(form.ports.iter().any(|(key, _)| key == "Season3Port"));
        assert!(form.registration && form.request_bodies && !form.proxy_capture);
        assert_eq!((form.session_seconds, form.max_worlds, form.tick_rate, form.log_level.as_str()), (86_400, 256, 30, "info"));
        form.write(&mut settings, &builds).unwrap();
        assert_eq!(render(&settings.lines, settings.newline), before);
        let mut season2_only = form.clone();
        season2_only.seasons.insert("season3".into(), false);
        season2_only.write(&mut settings, &builds).unwrap();
        assert_eq!(settings.get("AllowedBuilds"), Some("s02_65"));
        season2_only.seasons.insert("season2".into(), false);
        assert!(season2_only.write(&mut settings, &builds).is_err());
        let mut skins = form.clone();
        skins.unlocks.insert("WeaponSkins".into(), true);
        skins.write(&mut settings, &builds).unwrap();
        assert_eq!(settings.get("WeaponSkins"), Some("true"));
        assert_eq!(Form::read(&settings, &builds, &categories).unwrap().unlocks, skins.unlocks);

        let mut discord = form.clone();
        discord.mode = AuthMode::Discord;
        assert!(discord.write(&mut settings, &builds).is_err(), "Discord mode requires ClientID/Secret/GuildID");
        discord.discord_client_id = "123456789012345678".into();
        discord.discord_client_secret = "secret-value".into();
        discord.discord_guild_id = "987654321098765432".into();
        discord.discord_role_ids = "111222333444555666".into();
        discord.discord_max_username_changes = 5;
        discord.ip_rate_limit = false;
        discord.netcode_debug = true;
        discord.write(&mut settings, &builds).unwrap();
        let reloaded = Form::read(&settings, &builds, &categories).unwrap();
        assert_eq!(reloaded.mode, AuthMode::Discord);
        assert_eq!(reloaded.discord_client_id, "123456789012345678");
        assert_eq!(reloaded.discord_client_secret, "secret-value");
        assert_eq!(reloaded.discord_guild_id, "987654321098765432");
        assert_eq!(reloaded.discord_role_ids, "111222333444555666");
        assert_eq!(reloaded.discord_max_username_changes, 5);
        assert!(!reloaded.ip_rate_limit);
        assert!(reloaded.netcode_debug);
    }

    #[test]
    fn playlist_names_cannot_shadow_or_receive_global_settings() {
        let mut settings = Settings { path: PathBuf::new(), newline: "\n", lines: parse(
            "[Playlist season3.custom-1]\nName=My playlist\n[Server]\nName=My server\n") };
        assert_eq!(settings.get("Name"),Some("My server"));
        settings.set("Server","Name","New server".into());
        assert_eq!(render(&settings.lines,"\n"),"[Playlist season3.custom-1]\nName=My playlist\n[Server]\nName=New server\n");
    }
}
