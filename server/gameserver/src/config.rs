//! Settings, read once at startup: from the environment that server/config.cjs sets, or from the rules the
//! server gives a player's PC.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, ensure};

use crate::content;
use crate::game::plausibility::HitChecks;
use crate::game::practice::{LoadoutChange, Settings, ZombieHorde};
use crate::wire::Id;

pub struct Config {
    pub world_map: Id,
    pub menu_world: bool,
    pub runtime_delay: Duration,
    pub secondary_stream_delay: Duration,
    pub admin: Option<String>,
    pub trace: Option<String>,
    pub practice: Settings,
    /// World ticks per second.
    pub tick_rate: u32,
    pub hit_checks: HitChecks,
    pub noclip_lock: HitChecks,
    /// Bots fill open match slots using this difficulty preset.
    pub bots: Option<crate::game::bots::Preset>,
    /// XP multiplier for kills/assists against bots (0.0 to 1.0); match/objective XP scales by bot ratio.
    pub bot_xp_multiplier: f32,
    /// Lets bullets pass through teammates' bodies to hit enemies behind them.
    pub collision_improvements: bool,
    /// Rewinds victim poses by measured shooter latency for hit, passthrough and melee checks.
    pub lag_compensation: bool,
    /// Emits detailed netcode and lag-compensation telemetry events in gameserver.ndjson.
    pub netcode_debug: bool,
}

/// Where this machine keeps match recordings and the most bytes they may take; None without a limit. Never part of
/// the rules a player's PC gets.
pub fn recordings(log_dir: &std::path::Path) -> anyhow::Result<Option<(std::path::PathBuf, u64)>> {
    let Some(text) = environment("XD_MATCH_RECORDINGS_MB") else { return Ok(None) };
    let megabytes = whole(Some(&text), "XD_MATCH_RECORDINGS_MB", 0, 10_000_000)?;
    let directory = environment("XD_MATCH_RECORDINGS_DIR").map_or_else(|| log_dir.join("recordings"), Into::into);
    Ok((megabytes != 0).then_some((directory, megabytes << 20)))
}

/// What only a game server next to the backend and the proxy has.
pub struct Local {
    pub matchmaking_key: Option<[u8; 32]>,
    pub backend: String,
    pub proxy: SocketAddr,
    /// Running worlds (menus, Practice ranges and matches) this process hosts at once.
    pub max_worlds: usize,
}

pub fn environment(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

impl Local {
    pub fn from_env() -> anyhow::Result<Self> {
        let text = environment;
        let is_node = text("XD_FEDERATION_ROLE").as_deref().is_some_and(|r| r.eq_ignore_ascii_case("node"));
        let raw_key = text("XD_MATCHMAKING_KEY");
        let matchmaking_key = match raw_key.as_deref() {
            Some(value) if !value.trim().is_empty() => Some(matchmaking_key(Some(value))?),
            _ if is_node => None,
            _ => Some(matchmaking_key(None)?),
        };
        Ok(Self {
            matchmaking_key,
            backend: text("XD_BACKEND_CONSOLE").context("XD_BACKEND_CONSOLE is not set; start the server with Start-Server.bat")?,
            proxy: proxy_address(text("XD_PROXY_CONSOLE").as_deref())?,
            max_worlds: whole(text("XD_GAMESERVER_MAX_WORLDS").as_deref(), "XD_GAMESERVER_MAX_WORLDS", 1, 100_000)? as usize,
        })
    }
}

impl Config {
    pub fn read(text: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Self> {
        let delay = |name: &str| -> anyhow::Result<Duration> {
            let Some(value) = text(name) else { return Ok(Duration::ZERO) };
            let milliseconds = value.parse::<u64>().with_context(|| format!("{name} must be milliseconds"))?;
            Ok(Duration::from_millis(milliseconds))
        };
        Ok(Self {
            world_map: {
                let name = text("XD_GAMESERVER_MAP").context("XD_GAMESERVER_MAP is not set")?;
                content::get().map(&name).with_context(|| format!("XD_GAMESERVER_MAP={name}"))?
            },
            menu_world: text("XD_GAMESERVER_WORLD").is_some_and(|kind| kind == "menu"),
            runtime_delay: delay("XD_GAMESERVER_RUNTIME_DELAY_MS")?,
            secondary_stream_delay: delay("XD_GAMESERVER_SECONDARY_STREAM_DELAY_MS")?,
            admin: text("XD_GAMESERVER_ADMIN"),
            trace: text("XD_GAMESERVER_TRACE"),
            practice: practice_settings(text)?,
            tick_rate: whole(text("XD_GAMESERVER_TICK_RATE").as_deref(), "XD_GAMESERVER_TICK_RATE", 1, 128)? as u32,
            hit_checks: block_or_log(text("XD_GAMESERVER_HIT_CHECKS").as_deref(), "XD_GAMESERVER_HIT_CHECKS")?,
            noclip_lock: block_or_log(text("XD_GAMESERVER_NOCLIP_LOCK").as_deref(), "XD_GAMESERVER_NOCLIP_LOCK")?,
            bots: bots(text("XD_MATCH_BOTS").as_deref())?,
            bot_xp_multiplier: bot_xp_multiplier(text("XD_MATCH_BOT_XP_MULTIPLIER").as_deref())?,
            collision_improvements: bool_flag(text("XD_COLLISION_IMPROVEMENTS").as_deref(), "XD_COLLISION_IMPROVEMENTS", true)?,
            lag_compensation: bool_flag(text("XD_LAG_COMPENSATION").as_deref(), "XD_LAG_COMPENSATION", true)?,
            netcode_debug: bool_flag(text("XD_NETCODE_DEBUG").as_deref(), "XD_NETCODE_DEBUG", false)?,
        })
    }
}

/// A required whole number from server.ini, which server/config.cjs passes on.
fn whole(text: Option<&str>, name: &str, min: u64, max: u64) -> anyhow::Result<u64> {
    let text = text.with_context(|| format!("{name} is not set; start the server with Start-Server.bat"))?;
    text.parse::<u64>().ok().filter(|number| (min..=max).contains(number))
        .with_context(|| format!("{name} must be a whole number from {min} to {max}"))
}

fn block_or_log(text: Option<&str>, name: &str) -> anyhow::Result<HitChecks> {
    match text.map(str::to_ascii_lowercase).as_deref() {
        Some("block") => Ok(HitChecks::Block),
        Some("log") => Ok(HitChecks::Log),
        _ => anyhow::bail!("{name} must be Block or Log; start the server with Start-Server.bat"),
    }
}

fn bots(text: Option<&str>) -> anyhow::Result<Option<crate::game::bots::Preset>> {
    use crate::game::bots::{Difficulty, Preset};
    match text.map(str::to_ascii_lowercase).as_deref() {
        Some("off") => Ok(None),
        Some("weak") => Ok(Some(Preset::Fixed(Difficulty::Weak))),
        Some("medium") => Ok(Some(Preset::Fixed(Difficulty::Medium))),
        Some("strong") => Ok(Some(Preset::Fixed(Difficulty::Strong))),
        Some("random") => Ok(Some(Preset::Random)),
        _ => anyhow::bail!("XD_MATCH_BOTS must be Off, Weak, Medium, Strong or Random; start the server with Start-Server.bat"),
    }
}

fn bot_xp_multiplier(text: Option<&str>) -> anyhow::Result<f32> {
    let Some(text) = text else { return Ok(0.25); };
    let value = text.parse::<f32>().ok().filter(|v| v.is_finite() && (0.0..=1.0).contains(v))
        .with_context(|| format!("XD_MATCH_BOT_XP_MULTIPLIER must be a number from 0.0 to 1.0 (got {text})"))?;
    Ok(value)
}

fn bool_flag(text: Option<&str>, name: &str, default: bool) -> anyhow::Result<bool> {
    match text.map(str::to_ascii_lowercase).as_deref() {
        None => Ok(default),
        Some("true" | "1") => Ok(true),
        Some("false" | "0") => Ok(false),
        Some(other) => anyhow::bail!("{name} must be true or false (got {other})"),
    }
}

fn proxy_address(text: Option<&str>) -> anyhow::Result<SocketAddr> {
    let address: SocketAddr = text.context("XD_PROXY_CONSOLE is not set; start the server with Start-Server.bat")?
        .parse().context("XD_PROXY_CONSOLE must be a loopback host:port")?;
    ensure!(address.ip().is_loopback() && address.port() != 0, "XD_PROXY_CONSOLE must be a loopback host:port");
    Ok(address)
}

fn practice_settings(text: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Settings> {
    let defaults = Settings::default();
    let number = |name: &str, max: u64| -> anyhow::Result<Option<u64>> {
        let Some(value) = text(name) else { return Ok(None) };
        let number = value.parse::<u64>().ok().filter(|number| *number <= max)
            .with_context(|| format!("{name} must be a whole number from 0 to {max}"))?;
        Ok(Some(number))
    };
    let session = match number("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", 1440)? {
        Some(0) => anyhow::bail!("XD_GAMESERVER_PRACTICE_SESSION_MINUTES must be at least 1"),
        Some(minutes) => Duration::from_secs(minutes * 60),
        None => defaults.session,
    };
    let loadout_change = match text("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE").map(|value| value.to_ascii_lowercase()).as_deref() {
        None | Some("immediate") => LoadoutChange::Immediate,
        Some("respawn") => LoadoutChange::Respawn,
        Some(_) => anyhow::bail!("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE must be Immediate or Respawn"),
    };
    let players_per_world = match number("XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD", 64)? {
        Some(0) => anyhow::bail!("XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD must be at least 1"),
        Some(players) => players as usize,
        None => defaults.players_per_world,
    };
    let zombie_horde = match text("XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE").map(|value| value.to_ascii_lowercase()).as_deref() {
        None | Some("rabbidhunt") => ZombieHorde::RabbidHunt,
        Some("off") => ZombieHorde::Off,
        Some("ready") => ZombieHorde::Ready,
        Some(_) => anyhow::bail!("XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE must be Off, RabbidHunt or Ready"),
    };
    let ability_bots = bool_flag(text("XD_GAMESERVER_PRACTICE_ABILITY_BOTS").as_deref(), "XD_GAMESERVER_PRACTICE_ABILITY_BOTS", true)?;
    Ok(Settings { session, loadout_change, players_per_world, zombie_horde, ability_bots })
}

fn matchmaking_key(text: Option<&str>) -> anyhow::Result<[u8; 32]> {
    let text = text.context("missing internal matchmaking key; start the server with Start-Server.bat")?;
    let bytes = crate::wire::hex::decode(text).context("invalid internal matchmaking key")?;
    ensure!(text.len() == 64, "the internal matchmaking key must be 64 hex digits");
    Ok(bytes.try_into().expect("32 bytes"))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Duration;

    use crate::game::practice::{LoadoutChange, Settings, ZombieHorde};

    #[test]
    fn proxy_console_requires_a_loopback_address() {
        assert_eq!(super::proxy_address(Some("127.0.0.1:20097")).unwrap().port(), 20097);
        assert!(super::proxy_address(Some("[::1]:20097")).is_ok());
        for value in [None, Some(""), Some("127.0.0.1:0"), Some("0.0.0.0:20097"), Some("192.0.2.1:20097")] {
            assert!(super::proxy_address(value).is_err());
        }
    }

    fn practice(values: &[(&str, &str)]) -> anyhow::Result<Settings> {
        let values: HashMap<String, String> = values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        super::practice_settings(&|name: &str| values.get(name).cloned())
    }

    #[test]
    fn practice_settings_default_to_an_hour() {
        assert_eq!(practice(&[]).unwrap(), Settings::default());
        let settings = practice(&[("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "15"),
            ("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "Respawn"), ("XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD", "16"),
            ("XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE", "Ready"), ("XD_GAMESERVER_PRACTICE_ABILITY_BOTS", "false")]).unwrap();
        assert_eq!(settings, Settings { session: Duration::from_secs(900), loadout_change: LoadoutChange::Respawn, players_per_world: 16,
            zombie_horde: ZombieHorde::Ready, ability_bots: false });
        for (name, value) in [("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "0"), ("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "1441"),
            ("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "later"), ("XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD", "0"),
            ("XD_GAMESERVER_PRACTICE_PLAYERS_PER_WORLD", "65"), ("XD_GAMESERVER_PRACTICE_ZOMBIE_HORDE", "on"),
            ("XD_GAMESERVER_PRACTICE_ABILITY_BOTS", "many")] {
            assert!(practice(&[(name, value)]).is_err(), "{name}={value}");
        }
    }

    #[test]
    fn world_limits_are_required_and_bounded() {
        assert_eq!(super::whole(Some("30"), "XD_GAMESERVER_TICK_RATE", 1, 128).unwrap(), 30);
        for value in [None, Some(""), Some("0"), Some("129"), Some("-1"), Some("thirty")] {
            assert!(super::whole(value, "XD_GAMESERVER_TICK_RATE", 1, 128).is_err(), "{value:?}");
        }
    }

    #[test]
    fn hit_checks_block_or_only_log() {
        assert_eq!(super::block_or_log(Some("block"), "CHECKS").unwrap(), crate::game::plausibility::HitChecks::Block);
        assert_eq!(super::block_or_log(Some("Log"), "CHECKS").unwrap(), crate::game::plausibility::HitChecks::Log);
        for value in [None, Some(""), Some("off")] {
            assert!(super::block_or_log(value, "CHECKS").is_err(), "{value:?}");
        }
    }

    #[test]
    fn matchmaking_key_is_32_hex_bytes() {
        assert_eq!(super::matchmaking_key(Some(&"11".repeat(32))).unwrap(), [0x11; 32]);
        assert!(super::matchmaking_key(None).is_err());
        assert!(super::matchmaking_key(Some("11")).is_err());
        assert!(super::matchmaking_key(Some(&"zz".repeat(32))).is_err());
    }

    #[test]
    fn bool_flag_defaults_and_validates() {
        assert!(super::bool_flag(None, "XD_COLLISION_IMPROVEMENTS", true).unwrap());
        assert!(!super::bool_flag(None, "XD_COLLISION_IMPROVEMENTS", false).unwrap());
        assert!(super::bool_flag(Some("true"), "XD_COLLISION_IMPROVEMENTS", false).unwrap());
        assert!(super::bool_flag(Some("1"), "XD_COLLISION_IMPROVEMENTS", false).unwrap());
        assert!(!super::bool_flag(Some("FALSE"), "XD_COLLISION_IMPROVEMENTS", true).unwrap());
        assert!(!super::bool_flag(Some("0"), "XD_COLLISION_IMPROVEMENTS", true).unwrap());
        assert!(super::bool_flag(Some("yes"), "XD_COLLISION_IMPROVEMENTS", true).is_err());
    }
}
