//! The backend console (XD_BACKEND_CONSOLE): each player's owned store items and equipped
//! cosmetics, which the backend keeps and checks (server/backend/src/inventory.js). One command
//! per connection; the answer is `ok <json>` or `error <message>`.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, bail};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

use crate::wire::Id;

/// A cosmetic the client equips through the game server.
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
pub const OUTFIT: &str = "outfit.";

/// What a player brings into a session.
#[derive(Debug, Default)]
pub struct PlayerData {
    /// Owned store UIDs of the session's build.
    pub owned: Vec<Id>,
    /// Item UID of each equipped cosmetic.
    pub cosmetics: Vec<(Slot, Id)>,
    /// Character -> its preferred outfit.
    pub outfits: HashMap<Id, Id>,
}

#[derive(Deserialize)]
struct PlayerAnswer {
    owned: Vec<Id>,
    cosmetics: HashMap<String, Id>,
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

    pub async fn player(&self, profile: &str, app_build_id: &str) -> anyhow::Result<PlayerData> {
        let answer: PlayerAnswer = serde_json::from_str(&self.ask(&format!("player {profile} {app_build_id}")).await?)
            .context("invalid player answer from the backend")?;
        let mut player = PlayerData { owned: answer.owned, ..PlayerData::default() };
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

    /// Equips a cosmetic under its backend key (a slot name, or OUTFIT and a character); the
    /// backend refuses items the player does not own.
    pub async fn equip(&self, profile: &str, app_build_id: &str, key: &str, item: Id) -> anyhow::Result<()> {
        self.ask(&format!("equip {profile} {app_build_id} {key} {}", item.to_guid())).await.map(drop)
    }

    async fn ask(&self, command: &str) -> anyhow::Result<String> {
        let exchange = async {
            let mut stream = TcpStream::connect(&self.address).await?;
            stream.write_all(format!("{command}\n").as_bytes()).await?;
            let mut line = String::new();
            BufReader::new(stream.take(MAX_ANSWER as u64)).read_line(&mut line).await?;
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
            "\"outfit.75CD3A246160DE670002FE2E1349B63B\":\"841B42A264B04FFC00031AAD7F671BAF\"}}\n")).await;
        let player = Backend::new(address).player("c7891883-31db-48c4-8fbf-c4e55ae723d1", "main_1963").await.unwrap();
        assert_eq!(command.await.unwrap(), "player c7891883-31db-48c4-8fbf-c4e55ae723d1 main_1963\n");
        assert_eq!(player.owned, [Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap()]);
        assert_eq!(player.cosmetics, [(Slot::Pose, Id::from_guid("DD301E95618034980002E216CE7FAD6F").unwrap()),
            (Slot::PlayerCard, Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap())]);
        let de_rosa = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        assert_eq!(player.outfits, HashMap::from([(de_rosa, Id::from_guid("841B42A264B04FFC00031AAD7F671BAF").unwrap())]));
    }

    #[tokio::test]
    async fn refused_equips_are_errors() {
        let (address, command) = console("error 1C860E0F62D8894E000302642074F906 is not owned\n").await;
        let card = Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap();
        let error = Backend::new(address).equip("p", "main_1963", Slot::PlayerCard.name(), card).await.unwrap_err();
        assert_eq!(error.to_string(), "1C860E0F62D8894E000302642074F906 is not owned");
        assert_eq!(command.await.unwrap(), "equip p main_1963 playerCard 1C860E0F62D8894E000302642074F906\n");
    }
}
