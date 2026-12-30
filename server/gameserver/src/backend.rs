//! Loads and saves player inventories through the backend's console.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::console::Console;
use crate::game::loadout::{CustomLoadout, LoadoutId};
use crate::wire::Id;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Slot {
    Pose,
    PlayerCard,
    EmojiPack,
    Badge(u8),
}

impl Slot {
    pub const ALL: [Slot; 3] = [Slot::Pose, Slot::PlayerCard, Slot::EmojiPack];
    pub const BADGES: [Slot; 3] = [Slot::Badge(0), Slot::Badge(1), Slot::Badge(2)];

    /// The backend's name of the slot.
    pub fn name(self) -> &'static str {
        match self {
            Slot::Pose => "pose",
            Slot::PlayerCard => "playerCard",
            Slot::EmojiPack => "emojiPack",
            Slot::Badge(index) => ["badge.0", "badge.1", "badge.2"][usize::from(index)],
        }
    }
}

/// The backend's key of a character's preferred outfit: this prefix and the character's GUID.
const OUTFIT: &str = "outfit.";

pub fn outfit_key(character: Id) -> String {
    format!("{OUTFIT}{}", character.to_guid())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WeaponProgress {
    pub xp: u32,
    pub level: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StatHistoryEntry {
    pub wlr: u32,
    pub kdr: u32,
    pub spm: u32,
    pub dpm: u32,
    pub mmr: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SavedResultRow {
    pub profile: String,
    pub name: String,
    pub team: usize,
    /// Results saved before the faction was kept have none.
    #[serde(default)]
    pub faction: Option<i32>,
    pub level: i32,
    #[serde(default)]
    pub prestige_level: i32,
    #[serde(default)]
    pub is_prestiging: bool,
    pub outfit: Option<Id>,
    pub weapon_item: Option<Id>,
    pub weapon_modifiers: Vec<Id>,
    pub kills: i32,
    pub deaths: i32,
    pub assists: i32,
    pub score: i32,
    pub damage: i32,
    pub damage_received: i32,
    pub headshot_kills: i32,
    pub healing_done: i32,
    pub captures: i32,
    pub objective_score: i32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SavedMatchResult {
    #[serde(default)]
    pub match_id: Option<Id>,
    pub map_key: String,
    pub mode_key: String,
    pub score_limit: i32,
    pub capacity: usize,
    pub scores: [i32; 2],
    pub winners: Vec<usize>,
    pub local_team: Option<usize>,
    pub xp_before: i32,
    pub xp_after: i32,
    pub level_before: i32,
    pub level_after: i32,
    pub rows: Vec<SavedResultRow>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrestigeState {
    #[serde(default)]
    pub is_prestiging: bool,
    #[serde(default)]
    pub can_prestige: bool,
    #[serde(default)]
    pub tokens: u32,
    #[serde(default)]
    pub locked_track_gear: Vec<Id>,
    #[serde(default)]
    pub locked_vault_gear: Vec<Id>,
    #[serde(default)]
    pub permanent_unlocks: Vec<Id>,
}

impl PrestigeState {
    pub fn is_locked(&self, item: Id) -> bool {
        self.is_prestiging
            && (self.locked_track_gear.contains(&item) || self.locked_vault_gear.contains(&item))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PrestigeUnlockAnswer {
    pub item_uid: Id,
    pub is_vault: bool,
    pub unlock_all_vault: bool,
    pub tokens: u32,
    pub prestige: PrestigeState,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProgressionData {
    pub xp: i32,
    pub level: i32,
    pub prestige_xp: i32,
    pub prestige_level: i32,
    #[serde(default)]
    pub prestige: PrestigeState,
    pub matches_played: u32,
    pub wins: u32,
    pub losses: u32,
    pub kills: u32,
    pub deaths: u32,
    pub assists: u32,
    pub score: u32,
    pub damage: u32,
    pub playtime_seconds: u32,
    pub mmr: f64,
    pub skill_rating: i32,
    pub wlr: f64,
    pub kdr: f64,
    pub spm: f64,
    pub dpm: f64,
    pub faction_playtime: HashMap<String, u32>,
    pub stat_history: Vec<StatHistoryEntry>,
    pub weapons: HashMap<Id, WeaponProgress>,
    pub stats: HashMap<Id, u32>,
    #[serde(default)]
    pub character_xp: HashMap<Id, u32>,
    /// The active opt-in legacy challenge group, and the earned XP of each opt-in group and progress of each custom quest.
    #[serde(default)]
    pub legacy_opted_in: Option<Id>,
    #[serde(default)]
    pub legacy_progress: HashMap<Id, u32>,
    /// The main server's custom quests (docs/custom-quests.md).
    #[serde(default)]
    pub quests: Vec<CustomQuest>,
    #[serde(default)]
    pub daily_challenges: Vec<DailyChallenge>,
    /// The current daily period, in Unix seconds.
    #[serde(default)]
    pub daily_start: u32,
    #[serde(default)]
    pub daily_end: u32,
    pub last_match_result: Option<SavedMatchResult>,
}

/// A statistic to reach for a skin; the backend knows the texts and the skin.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomQuest {
    pub id: u16,
    pub stat_uid: Id,
    pub threshold: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DailyChallenge {
    pub challenge_uid: Id,
    pub difficulty: DailyDifficulty,
    pub threshold: u32,
    pub progress: u32,
    pub completed: bool,
}

/// `ChallengeDifficulty` without Onboarding.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum DailyDifficulty {
    Easy = 1,
    Medium = 2,
    Hard = 3,
}

impl Default for ProgressionData {
    fn default() -> Self {
        Self {
            xp: 0,
            level: 1,
            prestige_xp: 0,
            prestige_level: 1,
            prestige: PrestigeState::default(),
            matches_played: 0,
            wins: 0,
            losses: 0,
            kills: 0,
            deaths: 0,
            assists: 0,
            score: 0,
            damage: 0,
            playtime_seconds: 0,
            mmr: 12.5,
            skill_rating: 0,
            wlr: 0.0,
            kdr: 0.0,
            spm: 0.0,
            dpm: 0.0,
            faction_playtime: HashMap::new(),
            stat_history: Vec::new(),
            weapons: HashMap::new(),
            stats: HashMap::new(),
            character_xp: HashMap::new(),
            legacy_opted_in: None,
            legacy_progress: HashMap::new(),
            quests: Vec::new(),
            daily_challenges: Vec::new(),
            daily_start: 0,
            daily_end: 0,
            last_match_result: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchCompleteRequest {
    pub xp_gained: i32,
    pub kills: i32,
    pub deaths: i32,
    pub assists: i32,
    pub headshots: i32,
    pub score: i32,
    pub damage: i32,
    pub healing: i32,
    pub captures: i32,
    pub best_streak: i32,
    pub playtime_seconds: u32,
    pub won: bool,
    pub lost: bool,
    pub mvp: bool,
    pub faction_playtime: HashMap<String, u32>,
    pub weapon_xp: HashMap<String, u32>,
    pub stat_deltas: HashMap<String, u32>,
    /// Statistics that keep the player's best match: the value this one reached.
    pub stat_bests: HashMap<&'static str, u32>,
    pub character_xp: HashMap<String, u32>,
    pub last_match_result: SavedMatchResult,
}

/// Anti-cheat telemetry summary reported to the backend (and forwarded to Central when federated).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AntiCheatReport {
    pub match_id: String,
    pub username: String,
    pub shots_over_cadence: u64,
    pub implausible_moves: u64,
    pub rejected_hits: std::collections::BTreeMap<String, u64>,
    pub kills: i32,
    pub deaths: i32,
    /// Approximate match position when the report was emitted; used by the panel's replay shortcut.
    pub recording_seconds: u32,
    pub flags: Vec<crate::game::Flag>,
}

/// The career totals of a match the player left before its end.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchLeftRequest {
    pub kills: i32,
    pub deaths: i32,
    pub assists: i32,
    pub score: i32,
    pub damage: i32,
    pub playtime_seconds: u32,
    pub faction_playtime: HashMap<String, u32>,
    /// Challenge and badge statistics earned until then.
    pub stat_deltas: HashMap<String, u32>,
    pub stat_bests: HashMap<&'static str, u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchCompleteAnswer {
    pub xp_before: i32,
    pub level_before: i32,
    pub xp_after: i32,
    pub level_after: i32,
    pub match_skill_rating: i32,
    pub newly_unlocked: Vec<Id>,
    pub progression: ProgressionData,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct BoosterActivation {
    pub remaining: [u64; 2],
    pub stock: u32,
}

#[derive(Debug, Default)]
pub struct PlayerData {
    pub boosters: [u64; 2],
    /// Owned store UIDs of the session's build.
    pub owned: Vec<Id>,
    /// How many the player has of owned store items they have more than one of.
    pub quantities: HashMap<Id, i32>,
    /// Set when the backend shows a rewards track.
    pub rewards_track: Option<RewardsTrack>,
    /// Item UID of each equipped cosmetic.
    pub cosmetics: Vec<(Slot, Id)>,
    pub outfits: HashMap<Id, Id>,
    pub loadouts: HashMap<usize, CustomLoadout>,
    /// The loadout the player last selected, which the next world's loadout menu opens on.
    pub selected_loadout: Option<LoadoutId>,
    /// The playlists of the player's custom playlist.
    pub custom_playlists: Vec<Id>,
    /// Item UIDs of unearned challenge rewards: a loadout using one is shown but cannot be selected.
    pub challenge_locked: HashSet<Id>,
    pub progression: ProgressionData,
}

impl PlayerData {
    /// The store items the client counts as owned, each with its quantity: the player's items and the XP of
    /// their rewards tracks, which the client reads as the quantity of a track's own item.
    pub fn store_quantities(&self) -> Vec<(Id, i32)> {
        let track = self.rewards_track.iter().flat_map(|track| track.progress.iter().map(|(&item, &xp)| (item, xp)));
        self.owned.iter().map(|&item| (item, self.quantities.get(&item).copied().unwrap_or(1))).chain(track).collect()
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct RewardsTrack {
    /// The XP in each open track, by the store UID the client counts it in.
    progress: HashMap<Id, i32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerAnswer {
    #[serde(default)]
    quantities: HashMap<Id, i32>,
    #[serde(default)]
    rewards_track: Option<RewardsTrack>,
    #[serde(default)]
    boosters: [u64; 2],
    owned: Vec<Id>,
    cosmetics: HashMap<String, Id>,
    loadouts: HashMap<usize, CustomLoadout>,
    selected_loadout: Option<SelectedLoadout>,
    #[serde(default)]
    custom_playlists: Vec<Id>,
    #[serde(default)]
    challenge_locked: Vec<Id>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum SelectedLoadout {
    Custom(usize),
    Preset(Id),
}

/// The answer for a player who owns every store item stays below this.
const MAX_ANSWER: usize = 1 << 20;

#[derive(Clone)]
pub struct Backend {
    console: Console,
}

impl Backend {
    pub fn new(address: String) -> Self {
        Self { console: Console::Loopback { service: "backend", address } }
    }

    /// The backend behind a player's link to the server.
    pub fn linked(link: Arc<crate::peer::Link>) -> Self {
        Self { console: Console::Link { service: "backend", link } }
    }

    pub async fn check_session(&self, session: &str, profile: &str, app_build_id: &str) -> anyhow::Result<()> {
        self.ask(&format!("session {session} {profile} {app_build_id}")).await.map(drop)
    }

    pub async fn player(&self, profile: &str, app_build_id: &str) -> anyhow::Result<PlayerData> {
        let answer: PlayerAnswer = serde_json::from_str(&self.ask(&format!("player {profile} {app_build_id}")).await?)
            .context("invalid player answer from the backend")?;
        let selected_loadout = answer.selected_loadout.map(|selected| match selected {
            SelectedLoadout::Custom(index) => LoadoutId::Custom(index),
            SelectedLoadout::Preset(id) => LoadoutId::Preset(id),
        });
        let mut player = PlayerData { boosters: answer.boosters, owned: answer.owned, quantities: answer.quantities, rewards_track: answer.rewards_track, loadouts: answer.loadouts, selected_loadout,
            custom_playlists: answer.custom_playlists,
            challenge_locked: answer.challenge_locked.into_iter().collect(), ..PlayerData::default() };
        for (key, item) in answer.cosmetics {
            match key.strip_prefix(OUTFIT) {
                Some(character) => {
                    player.outfits.insert(Id::from_guid(character).context("invalid outfit key from the backend")?, item);
                }
                None => {
                    let slot = Slot::ALL.into_iter().chain(Slot::BADGES).find(|slot| slot.name() == key)
                        .with_context(|| format!("unknown cosmetic slot {key} from the backend"))?;
                    player.cosmetics.push((slot, item));
                }
            }
        }
        player.cosmetics.sort_by_key(|(slot, _)| Slot::ALL.into_iter().chain(Slot::BADGES).position(|known| known == *slot));
        Ok(player)
    }

    pub async fn activate_booster(&self, profile: &str, build: &str, store: Id) -> anyhow::Result<BoosterActivation> {
        serde_json::from_str(&self.ask(&format!("activate-booster {profile} {build} {}", store.to_guid())).await?)
            .context("invalid XP booster activation answer")
    }

    pub async fn use_boosters(&self, profile: &str, participation: &str, used: [u64; 2]) -> anyhow::Result<()> {
        self.ask(&format!("use-boosters {profile} {participation} {} {}", used[0], used[1])).await.map(drop)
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

    /// Makes an opt-in legacy challenge group the player's active one, or none.
    pub async fn legacy_opt_in(&self, profile: &str, group: Option<Id>) -> anyhow::Result<()> {
        let group = group.map_or_else(|| "none".to_owned(), |group| group.to_guid());
        self.ask(&format!("legacy-opt-in {profile} {group}")).await.map(drop)
    }

    /// Remembers the player's last selected custom slot or preset loadout.
    pub async fn select_loadout(&self, profile: &str, app_build_id: &str, loadout: LoadoutId) -> anyhow::Result<()> {
        let (kind, value) = match loadout {
            LoadoutId::Custom(index) => ("custom", index.to_string()),
            LoadoutId::Preset(id) => ("preset", id.to_guid()),
            LoadoutId::Admin => bail!("the admin loadout is not saved"),
        };
        self.ask(&format!("select-loadout {profile} {app_build_id} {kind} {value}")).await.map(drop)
    }

    /// Remembers the playlists of the player's custom playlist.
    pub async fn select_playlists(&self, profile: &str, app_build_id: &str, playlists: &[Id]) -> anyhow::Result<()> {
        let list = if playlists.is_empty() { "none".to_owned() } else {
            playlists.iter().map(|id| id.to_guid()).collect::<Vec<_>>().join(",")
        };
        self.ask(&format!("select-playlists {profile} {app_build_id} {list}")).await.map(drop)
    }

    pub async fn progression(&self, profile: &str, app_build_id: &str) -> anyhow::Result<ProgressionData> {
        serde_json::from_str(&self.ask(&format!("progression {profile} {app_build_id}")).await?)
            .context("invalid progression answer from the backend")
    }

    pub async fn record_match(&self, profile: &str, request: &MatchCompleteRequest) -> anyhow::Result<MatchCompleteAnswer> {
        let json = serde_json::to_string(request).expect("match complete JSON");
        serde_json::from_str(&self.ask(&format!("match-complete {profile} {json}")).await?)
            .context("invalid match-complete answer from the backend")
    }

    pub async fn record_leave(&self, profile: &str, request: &MatchLeftRequest) -> anyhow::Result<()> {
        let json = serde_json::to_string(request).expect("match left JSON");
        self.ask(&format!("match-left {profile} {json}")).await.map(drop)
    }

    pub async fn report_anticheat(&self, profile: &str, report: &AntiCheatReport) -> anyhow::Result<()> {
        let json = serde_json::to_string(report).expect("anticheat report JSON");
        self.ask(&format!("anticheat-report {profile} {json}")).await.map(drop)
    }

    pub async fn grant_xp(&self, profile: &str, amount: i32) -> anyhow::Result<()> {
        if amount <= 0 { return Ok(()); }
        self.ask(&format!("grant-xp {profile} {amount}")).await.map(drop)
    }

    pub async fn grant_weapon_xp(&self, profile: &str, weapon_uid: Id, amount: u32) -> anyhow::Result<()> {
        if amount == 0 || weapon_uid == Id::NULL { return Ok(()); }
        self.ask(&format!("grant-weapon-xp {profile} {} {amount}", weapon_uid.to_guid())).await.map(drop)
    }

    pub async fn grant_character_xp(&self, profile: &str, character: Id, amount: u32) -> anyhow::Result<()> {
        self.ask(&format!("grant-character-xp {profile} {} {amount}", character.to_guid())).await.map(drop)
    }

    pub async fn prestige_start(&self, profile: &str, app_build_id: &str) -> anyhow::Result<ProgressionData> {
        serde_json::from_str(&self.ask(&format!("prestige-start {profile} {app_build_id}")).await?)
            .context("invalid prestige-start answer from the backend")
    }

    pub async fn prestige_unlock(&self, profile: &str, item: Id) -> anyhow::Result<PrestigeUnlockAnswer> {
        serde_json::from_str(&self.ask(&format!("prestige-unlock {profile} {}", item.to_guid())).await?)
            .context("invalid prestige-unlock answer from the backend")
    }

    async fn ask(&self, command: &str) -> anyhow::Result<String> {
        self.console.ask(command, MAX_ANSWER).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
            "\"outfit.75CD3A246160DE670002FE2E1349B63B\":\"841B42A264B04FFC00031AAD7F671BAF\"},\"loadouts\":{}}\n")).await;
        let player = Backend::new(address).player("c7891883-31db-48c4-8fbf-c4e55ae723d1", "main_1963").await.unwrap();
        assert_eq!(command.await.unwrap(), "player c7891883-31db-48c4-8fbf-c4e55ae723d1 main_1963\n");
        assert_eq!(player.owned, [Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap()]);
        assert_eq!(player.cosmetics, [(Slot::Pose, Id::from_guid("DD301E95618034980002E216CE7FAD6F").unwrap()),
            (Slot::PlayerCard, Id::from_guid("1C860E0F62D8894E000302642074F906").unwrap())]);
        let de_rosa = Id::from_guid("75CD3A246160DE670002FE2E1349B63B").unwrap();
        assert_eq!(player.outfits, HashMap::from([(de_rosa, Id::from_guid("841B42A264B04FFC00031AAD7F671BAF").unwrap())]));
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
        let answer = format!("ok {{\"owned\":[],\"cosmetics\":{{}},\"loadouts\":{{\"3\":{json}}}}}\n");
        let (address, _) = console(Box::leak(answer.into_boxed_str())).await;
        let player = Backend::new(address).player("p", "main_1963").await.unwrap();
        assert_eq!(player.loadouts, HashMap::from([(3, loadout)]));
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
