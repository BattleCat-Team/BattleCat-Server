//! Process settings, read once from the environment at startup (server/config.cjs sets them).

use std::time::Duration;

use anyhow::{Context, ensure};

use crate::content;
use crate::game::practice::{LoadoutChange, Settings};
use crate::wire::Id;

pub struct Config {
    /// Map of non-Practice worlds (XD_GAMESERVER_MAP): the menu, or a plain match world.
    pub world_map: Id,
    /// Non-Practice joins enter the main-menu world (XD_GAMESERVER_WORLD=menu).
    pub menu_world: bool,
    /// Delay between the join result and the runtime streams (XD_GAMESERVER_RUNTIME_DELAY_MS).
    pub runtime_delay: Duration,
    /// Delay after opening runtime stream 2 (XD_GAMESERVER_SECONDARY_STREAM_DELAY_MS).
    pub secondary_stream_delay: Duration,
    /// HMAC key shared with the proxy for join and matchmaking tickets (XD_MATCHMAKING_KEY).
    pub matchmaking_key: [u8; 32],
    /// Loopback address of the admin console (XD_GAMESERVER_ADMIN).
    pub admin: Option<String>,
    /// tracing filter for transport diagnostics on stderr (XD_GAMESERVER_TRACE).
    pub trace: Option<String>,
    /// Practice sessions (XD_GAMESERVER_PRACTICE_SELECTION_SECONDS, _SESSION_MINUTES, _LOADOUT_CHANGE; server.ini [Practice]).
    pub practice: Settings,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let text = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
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
            matchmaking_key: matchmaking_key(text("XD_MATCHMAKING_KEY").as_deref())?,
            admin: text("XD_GAMESERVER_ADMIN"),
            trace: text("XD_GAMESERVER_TRACE"),
            practice: practice_settings(&text)?,
        })
    }
}

fn practice_settings(text: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Settings> {
    let defaults = Settings::default();
    let number = |name: &str, max: u64| -> anyhow::Result<Option<u64>> {
        let Some(value) = text(name) else { return Ok(None) };
        let number = value.parse::<u64>().ok().filter(|number| *number <= max)
            .with_context(|| format!("{name} must be a whole number from 0 to {max}"))?;
        Ok(Some(number))
    };
    let selection = number("XD_GAMESERVER_PRACTICE_SELECTION_SECONDS", 3600)?
        .map_or(defaults.selection, Duration::from_secs);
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
    let ability_refill = match text("XD_GAMESERVER_PRACTICE_ABILITY_REFILL_SECONDS") {
        Some(value) => {
            let seconds = value.parse::<f64>().ok().filter(|seconds| (0.0..=3600.0).contains(seconds))
                .context("XD_GAMESERVER_PRACTICE_ABILITY_REFILL_SECONDS must be a number from 0 to 3600")?;
            Duration::from_millis((seconds * 1000.0).round() as u64)
        }
        None => defaults.ability_refill,
    };
    Ok(Settings { selection, session, loadout_change, ability_refill })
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

    use crate::game::practice::{LoadoutChange, Settings};

    fn practice(values: &[(&str, &str)]) -> anyhow::Result<Settings> {
        let values: HashMap<String, String> = values.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        super::practice_settings(&|name: &str| values.get(name).cloned())
    }

    #[test]
    fn practice_settings_default_to_untimed_selection_and_an_hour() {
        assert_eq!(practice(&[]).unwrap(), Settings::default());
        let settings = practice(&[("XD_GAMESERVER_PRACTICE_SELECTION_SECONDS", "30"),
            ("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "15"), ("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "Respawn")]).unwrap();
        assert_eq!(settings, Settings { selection: Duration::from_secs(30), session: Duration::from_secs(900),
            loadout_change: LoadoutChange::Respawn, ..Settings::default() });
        for (name, value) in [("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "0"), ("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "1441"),
            ("XD_GAMESERVER_PRACTICE_SELECTION_SECONDS", "-1"), ("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "later")] {
            assert!(practice(&[(name, value)]).is_err(), "{name}={value}");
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
    fn practice_ability_refill_accepts_fractional_seconds_and_rejects_invalid_delays() {
        let name = "XD_GAMESERVER_PRACTICE_ABILITY_REFILL_SECONDS";
        for (text, milliseconds) in [("0", 0), ("0.225", 225), ("5", 5000), ("3600", 3_600_000)] {
            assert_eq!(practice(&[(name, text)]).unwrap().ability_refill, Duration::from_millis(milliseconds));
        }
        for text in ["-1", "3600.001", "NaN", "inf", "", "oops"] {
            assert!(practice(&[(name, text)]).is_err(), "{text}");
        }
    }
}
