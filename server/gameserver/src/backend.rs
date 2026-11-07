//! Loads and saves player inventories through the backend loopback console.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::game::loadout::CustomLoadout;
use crate::wire::Id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Slot {
    Pose,
    PlayerCard,
    EmojiPack,
}

impl Slot {
    pub const ALL: [Slot; 3] = [Slot::Pose, Slot::PlayerCard, Slot::EmojiPack];

    /// The backend's name of the slot.
    pub fn name(self) -> &'static str {
        match self {
            Slot::Pose => "pose",
            Slot::PlayerCard => "playerCard",
            Slot::EmojiPack => "emojiPack",
        }
    }
}

/// The backend's key of a character's preferred outfit: this prefix and the character's GUID.
const OUTFIT: &str = "outfit.";

pub fn outfit_key(character: Id) -> String {
    format!("{OUTFIT}{}", character.to_guid())
}

#[derive(Debug, Default)]
pub struct PlayerData {
    /// Owned store UIDs of the session's build.
    pub owned: Vec<Id>,
    /// Item UID of each equipped cosmetic.
    pub cosmetics: Vec<(Slot, Id)>,
    pub outfits: HashMap<Id, Id>,
    pub loadouts: HashMap<usize, CustomLoadout>,
    /// The backend's `zombieEasterEgg` flag: the Practice Zone's Rabbid hunt and horde.
    pub zombie_easter_egg: bool,
    /// `zombieEasterEggSkipButtons`: the horde's buttons show without the Rabbid hunt.
    pub zombie_easter_egg_skip_buttons: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Features {
    zombie_easter_egg: bool,
    zombie_easter_egg_skip_buttons: bool,
}

#[derive(Deserialize)]
struct PlayerAnswer {
    owned: Vec<Id>,
    cosmetics: HashMap<String, Id>,
    loadouts: HashMap<usize, CustomLoadout>,
    features: Features,
}

const TIMEOUT: Duration = Duration::from_secs(5);
/// The answer for a player who owns every store item stays below this.
const MAX_ANSWER: usize = 1 << 20;

pub struct Backend {
    address: String,
}

impl Backend {
    pub fn new(address: String) -> Self {
        Self { address }
    }

    pub async fn check_session(&self, session: &str, profile: &str, app_build_id: &str) -> anyhow::Result<()> {
        self.ask(&format!("session {session} {profile} {app_build_id}")).await.map(drop)
    }

    pub async fn player(&self, profile: &str, app_build_id: &str) -> anyhow::Result<PlayerData> {
        let answer: PlayerAnswer = serde_json::from_str(&self.ask(&format!("player {profile} {app_build_id}")).await?)
            .context("invalid player answer from the backend")?;
        let mut player = PlayerData { owned: answer.owned, loadouts: answer.loadouts,
            zombie_easter_egg: answer.features.zombie_easter_egg, zombie_easter_egg_skip_buttons: answer.features.zombie_easter_egg_skip_buttons,
            ..PlayerData::default() };
        for (key, item) in answer.cosmetics {
            match key.strip_prefix(OUTFIT) {
                Some(character) => {
                    player.outfits.insert(Id::from_guid(character).context("invalid outfit key from the backend")?, item);
                }
                None => {
                    let slot = Slot::ALL.into_iter().find(|slot| slot.name() == key)
                        .with_context(|| format!("unknown cosmetic slot {key} from the backend"))?;
                    player.cosmetics.push((slot, item));
                }
            }
        }
        player.cosmetics.sort_by_key(|(slot, _)| Slot::ALL.iter().position(|known| known == slot));
        Ok(player)
    }

    /// Equips a cosmetic under its backend key (a slot name or an outfit key); the
    /// backend refuses items the player does not own.
    pub async fn equip(&self, profile: &str, app_build_id: &str, key: &str, item: Id) -> anyhow::Result<()> {
        self.ask(&format!("equip {profile} {app_build_id} {key} {}", item.to_guid())).await.map(drop)
    }

    /// Saves a custom loadout; the backend refuses store items the player does not own.
    pub async fn save_loadout(&self, profile: &str, app_build_id: &str, index: usize, mode: &str, loadout: &CustomLoadout) -> anyhow::Result<CustomLoadout> {
        let json = serde_json::to_string(loadout).expect("custom loadout JSON");
        serde_json::from_str(&self.ask(&format!("loadout {profile} {app_build_id} {index} {mode} {json}")).await?)
            .context("invalid saved loadout from the backend")
    }

    async fn ask(&self, command: &str) -> anyhow::Result<String> {
        let exchange = async {
            let mut stream = TcpStream::connect(&self.address).await?;
            stream.write_all(format!("{command}\n").as_bytes()).await?;
            let mut line = String::new();
            BufReader::new(stream.take(MAX_ANSWER as u64 + 1)).read_line(&mut line).await?;
            ensure!(line.len() <= MAX_ANSWER && line.ends_with('\n'), "incomplete or oversized backend answer");
            anyhow::Ok(line)
        };
        let line = tokio::time::timeout(TIMEOUT, exchange).await
            .with_context(|| format!("the backend console at {} did not answer", self.address))?
            .with_context(|| format!("backend console at {}", self.address))?;
        match line.trim_end().split_once(' ') {
            Some(("ok", value)) => Ok(value.to_owned()),
            Some(("error", message)) => bail!("{message}"),
            _ => bail!("invalid answer from the backend console: {:?}", line.trim_end()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// A console that answers one connection with `answer` and returns the command it got.
    async fn console(answer: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            BufReader::new(read).read_line(&mut line).await.unwrap();
            write.write_all(answer.as_bytes()).await.unwrap();
            line
        });
        (address, task)
    }

    #[tokio::test]
    async fn player_data_lists_owned_items_and_cosmetics_in_slot_order() {
        let (address, command) = console(concat!("ok {\"owned\":[\"EC7D1F47612FE3410002CDD8A76C1205\"],",
            "\"cosmetics\":{\"playerCard\":\"1C860E0F62D8894E000302642074F906\",\"pose\":\"DD301E95618034980002E216CE7FAD6F\",",
            "\"outfit.75CD3A246160DE670002FE2E1349B63B\":\"841B42A264B04FFC00031AAD7F671BAF\"},\"loadouts\":{},",
            "\"features\":{\"zombieEasterEgg\":true,\"zombieEasterEggSkipButtons\":true}}\n")).await;
        let player = Backend::new(address).player("c7891883-31db-48c4-8fbf-c4e55ae723d1", "main_1963").await.unwrap();
        assert_eq!(command.await.unwrap(), "player c7891883-31db-48c4-8fbf-c4e55ae723d1 main_1963\n");
        assert_eq!(player.owned, [Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap()]);
        assert_eq!(player.cosmetics, [(Slot::Pose, Id::from_guid("DD301E95618034980002E216CE7FAD6F").unwrap()),
            (Slot::PlayerCard, Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap())]);
        let de_rosa = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        assert_eq!(player.outfits, HashMap::from([(de_rosa, Id::from_guid("841B42A264B04FFC00031AAD7F671BAF").unwrap())]));
        assert!(player.zombie_easter_egg && player.zombie_easter_egg_skip_buttons);
    }

    #[tokio::test]
    async fn saved_loadouts_come_back_as_they_were_saved() {
        let mut loadout = CustomLoadout::new(&crate::build::season3().custom_loadouts.default);
        loadout.name = "Two words".to_owned();
        let answer = format!("ok {}\n", serde_json::to_string(&loadout).unwrap());
        let (address, command) = console(Box::leak(answer.into_boxed_str())).await;
        let saved = Backend::new(address).save_loadout("p", "main_1963", 3, "edit", &loadout).await.unwrap();
        assert_eq!(saved, loadout);
        let command = command.await.unwrap();
        let json = command.strip_prefix("loadout p main_1963 3 edit ").unwrap().trim_end();
        let answer = format!("ok {{\"owned\":[],\"cosmetics\":{{}},\"loadouts\":{{\"3\":{json}}},\"features\":{{\"zombieEasterEgg\":false,\"zombieEasterEggSkipButtons\":false}}}}\n");
        let (address, _) = console(Box::leak(answer.into_boxed_str())).await;
        let player = Backend::new(address).player("p", "main_1963").await.unwrap();
        assert_eq!(player.loadouts, HashMap::from([(3, loadout)]));
        assert!(!player.zombie_easter_egg);
    }

    #[tokio::test]
    async fn refused_equips_are_errors() {
        let (address, command) = console("error 1C860E0F62D8894E000302642074F906 is not owned\n").await;
        let card = Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap();
        let error = Backend::new(address).equip("p", "main_1963", Slot::PlayerCard.name(), card).await.unwrap_err();
        assert_eq!(error.to_string(), "1C860E0F62D8894E000302642074F906 is not owned");
        assert_eq!(command.await.unwrap(), "equip p main_1963 playerCard 1C860E0F62D8894E000302642074F906\n");
    }

    #[tokio::test]
    async fn session_checks_reject_truncated_and_invalid_console_answers() {
        for (answer, succeeds) in [("ok {}\n", true), ("ok {}", false),
            ("error Your session has ended\n", false), ("unexpected\n", false)] {
            let (address, command) = console(answer).await;
            assert_eq!(Backend::new(address).check_session("session", "profile", "main_1963").await.is_ok(), succeeds);
            assert_eq!(command.await.unwrap(), "session session profile main_1963\n");
        }
    }
}
