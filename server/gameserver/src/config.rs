//! Process settings, read once from the environment at startup (server/config.cjs sets them).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, ensure};

use crate::build;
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
    /// Practice sessions (XD_GAMESERVER_PRACTICE_SESSION_MINUTES, _LOADOUT_CHANGE; server.ini [Practice]).
    pub practice: Settings,
    /// Build name -> store UIDs every player owns: the build's items of the store item
    /// categories in XD_UNLOCKS (server.ini [Unlocks]), unreleased placeholders only with
    /// XD_UNRELEASED_STORE_ITEMS=true (server.ini [Developer]).
    pub owned_store_items: HashMap<&'static str, Arc<[Id]>>,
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
            owned_store_items: owned_store_items(text("XD_UNLOCKS").as_deref().unwrap_or(""),
                switch(text("XD_UNRELEASED_STORE_ITEMS").as_deref(), "XD_UNRELEASED_STORE_ITEMS")?)?,
        })
    }
}

fn switch(value: Option<&str>, name: &str) -> anyhow::Result<bool> {
    match value {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(_) => anyhow::bail!("{name} must be true or false"),
    }
}

/// The client reads at most 0x2000 entries per list of the ownership event.
const MAX_OWNED_STORE_ITEMS: usize = 0x2000;

/// Each build's store UIDs of a comma-separated list of store item categories.
fn owned_store_items(categories: &str, unreleased: bool) -> anyhow::Result<HashMap<&'static str, Arc<[Id]>>> {
    let mut categories: Vec<&str> = categories.split(',').map(str::trim).filter(|category| !category.is_empty()).collect();
    categories.sort_unstable();
    categories.dedup();
    for category in &categories {
        ensure!(build::all().iter().any(|build| build.store_items.contains_key(*category)),
            "XD_UNLOCKS names {category}, which is no store item category");
    }
    let mut owned = HashMap::new();
    for build in build::all() {
        let items: Vec<Id> = categories.iter().filter_map(|category| build.store_items.get(*category)).flatten()
            .filter(|item| unreleased || !item.unreleased).map(|item| item.store).collect();
        ensure!(items.len() <= MAX_OWNED_STORE_ITEMS, "XD_UNLOCKS unlocks more than {MAX_OWNED_STORE_ITEMS} {} store items", build.name);
        owned.insert(build.name.as_str(), items.into());
    }
    Ok(owned)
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
    Ok(Settings { session, loadout_change })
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
    fn practice_settings_default_to_an_hour() {
        assert_eq!(practice(&[]).unwrap(), Settings::default());
        let settings = practice(&[("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "15"),
            ("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "Respawn")]).unwrap();
        assert_eq!(settings, Settings { session: Duration::from_secs(900), loadout_change: LoadoutChange::Respawn });
        for (name, value) in [("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "0"), ("XD_GAMESERVER_PRACTICE_SESSION_MINUTES", "1441"),
            ("XD_GAMESERVER_PRACTICE_LOADOUT_CHANGE", "later")] {
            assert!(practice(&[(name, value)]).is_err(), "{name}={value}");
        }
    }

    #[test]
    fn unlocked_categories_own_each_builds_store_items() {
        for build in crate::build::all() {
            let owned = |categories, unreleased| super::owned_store_items(categories, unreleased).unwrap()[build.name.as_str()].clone();
            assert!(owned("", true).is_empty());
            let released = |category: &str| build.store_items[category].iter().filter(|item| !item.unreleased).count();
            assert_eq!(owned(" PlayerCards,PlayerCards ", false).len(), released("PlayerCards"));
            assert_eq!(owned("PlayerCards,Badges", false).len(), released("PlayerCards") + released("Badges"));
            assert_eq!(owned("PlayerCards,Badges", true).len(), build.store_items["PlayerCards"].len() + build.store_items["Badges"].len());
        }
        assert!(super::owned_store_items("Hats", false).is_err());
        assert!(super::switch(Some("yes"), "XD_UNRELEASED_STORE_ITEMS").is_err());
    }

    #[test]
    fn matchmaking_key_is_32_hex_bytes() {
        assert_eq!(super::matchmaking_key(Some(&"11".repeat(32))).unwrap(), [0x11; 32]);
        assert!(super::matchmaking_key(None).is_err());
        assert!(super::matchmaking_key(Some("11")).is_err());
        assert!(super::matchmaking_key(Some(&"zz".repeat(32))).is_err());
    }
}
