//! Process settings, read once from the environment at startup (server/config.cjs sets them).

use std::time::Duration;

use anyhow::{Context, ensure};

use crate::game::maps;
use crate::wire::Id;

pub struct Config {
    /// Map of non-Practice worlds (XD_GAMESERVER_MAP): the menu, or a plain match world.
    pub world_map: Id,
    /// Map of Practice worlds (XD_GAMESERVER_PRACTICE_MAP).
    pub practice_map: Id,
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
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let text = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
        let map = |name: &str| -> anyhow::Result<Id> {
            let value = text(name).unwrap_or_else(|| maps::DEFAULT.to_owned());
            maps::resolve(&value).with_context(|| format!("{name}={value}"))
        };
        let delay = |name: &str| -> anyhow::Result<Duration> {
            let Some(value) = text(name) else { return Ok(Duration::ZERO) };
            let milliseconds = value.parse::<u64>().with_context(|| format!("{name} must be milliseconds"))?;
            Ok(Duration::from_millis(milliseconds))
        };
        Ok(Self {
            world_map: map("XD_GAMESERVER_MAP")?,
            practice_map: map("XD_GAMESERVER_PRACTICE_MAP")?,
            menu_world: text("XD_GAMESERVER_WORLD").is_some_and(|kind| kind == "menu"),
            runtime_delay: delay("XD_GAMESERVER_RUNTIME_DELAY_MS")?,
            secondary_stream_delay: delay("XD_GAMESERVER_SECONDARY_STREAM_DELAY_MS")?,
            matchmaking_key: matchmaking_key(text("XD_MATCHMAKING_KEY").as_deref())?,
            admin: text("XD_GAMESERVER_ADMIN"),
            trace: text("XD_GAMESERVER_TRACE"),
        })
    }
}

fn matchmaking_key(text: Option<&str>) -> anyhow::Result<[u8; 32]> {
    let text = text.context("missing internal matchmaking key; start the server with Start-Server.bat")?;
    let bytes = crate::wire::hex::decode(text).context("invalid internal matchmaking key")?;
    ensure!(text.len() == 64, "the internal matchmaking key must be 64 hex digits");
    Ok(bytes.try_into().expect("32 bytes"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn matchmaking_key_is_32_hex_bytes() {
        assert_eq!(super::matchmaking_key(Some(&"11".repeat(32))).unwrap(), [0x11; 32]);
        assert!(super::matchmaking_key(None).is_err());
        assert!(super::matchmaking_key(Some("11")).is_err());
        assert!(super::matchmaking_key(Some(&"zz".repeat(32))).is_err());
    }
}
