//! Match recordings: where every soldier stood and looked, what was shot and hit, and what the bots were after, for the
//! replay viewer in the tools repository (`tools/match-replay`, which describes the format). A match encodes its
//! recording in blocks of a few seconds; one thread writes the files, so that a slow disk never holds up a match.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::Instant;

use anyhow::Context;
use serde_json::{Value, json};

use crate::eventlog::EventLog;
use crate::wire::{Id, Writer};

const MAGIC: &[u8; 8] = b"BCREC\x01\0\0";
const EXTENSION: &str = "bcrec";
/// Every block can be read without the ones before it, so a lost block or a crash costs no more than this.
const BLOCK_MS: u64 = 5_000;
/// Blocks that may wait for the disk: five seconds of 1024 matches.
const QUEUE: usize = 1024;
/// The most of a recording one answer of the console holds.
const PART: u64 = 4 << 20;
/// The most recordings one search finds.
const FOUND: usize = 100;

mod kind {
    pub const TIME: u32 = 0;
    pub const POSE: u32 = 1;
    pub const AIM: u32 = 2;
    pub const SHOT: u32 = 3;
    pub const DAMAGE: u32 = 4;
    pub const REFUSED: u32 = 5;
    pub const EVENT: u32 = 6;
    pub const INTENT: u32 = 7;
    pub const NETWORK: u32 = 8;
}

enum Order {
    Open { file: u64, name: String, header: Vec<u8> },
    Append { file: u64, block: Vec<u8>, card: Value },
    Close { file: u64 },
}

/// What a list shows of a recording. It is kept next to the recording, as `<name>.json`.
struct Card {
    json: String,
    /// Names and IDs a search finds it by, lowercase.
    search: String,
    running: bool,
}

impl Card {
    fn new(card: &Value) -> Self {
        let players = card["players"].as_array().into_iter().flatten().flat_map(|player| [&player["name"], &player["profile"]]);
        let search = [&card["map"], &card["mode"], &card["match"]].into_iter().chain(players).filter_map(Value::as_str).collect::<Vec<_>>().join("\n").to_lowercase();
        Self { json: card.to_string(), search, running: card["running"] == true }
    }
}

/// A part of a recording.
pub struct Part {
    pub bytes: Vec<u8>,
    /// Of the whole recording so far.
    pub size: u64,
    /// Whether more is written to it.
    pub running: bool,
}

type Index = Arc<Mutex<BTreeMap<String, Card>>>;

/// The recordings of this machine.
pub struct Recordings {
    dir: PathBuf,
    index: Index,
    orders: Option<SyncSender<Order>>,
    writer: Option<JoinHandle<()>>,
    next: AtomicU64,
    /// Blocks lost because the disk could not keep up.
    lost: AtomicU64,
}

impl Recordings {
    /// Keeps at most `limit` bytes of finished recordings in `dir`; the oldest ones go first.
    pub fn open(dir: PathBuf, limit: u64, log: EventLog) -> std::io::Result<Self> {
        fs::create_dir_all(&dir)?;
        let index = Index::new(Mutex::new(read_cards(&dir)?));
        let (orders, inbox) = sync_channel(QUEUE);
        let (folder, cards) = (dir.clone(), index.clone());
        let writer = std::thread::Builder::new().name("match-recordings".into()).spawn(move || write(&folder, limit, &inbox, &cards, &log))?;
        Ok(Self { dir, index, orders: Some(orders), writer: Some(writer), next: AtomicU64::new(1), lost: AtomicU64::new(0) })
    }

    /// The newest recordings with a player, map, mode or match that `text` names; all of them without a text.
    pub fn find(&self, text: &str) -> Value {
        let text = text.to_lowercase();
        self.list(|card| card.search.contains(&text))
    }

    pub fn live(&self) -> Value { self.list(|card| card.running) }

    fn list(&self, shown: impl Fn(&Card) -> bool) -> Value {
        self.index.lock().expect("recordings").values().rev().filter(|card| shown(card)).take(FOUND)
            .map(|card| serde_json::from_str::<Value>(&card.json).expect("a card's own JSON")).collect()
    }

    /// What follows the recording's first `from` bytes, up to a limit.
    pub fn read(&self, name: &str, from: u64) -> anyhow::Result<Part> {
        // Asked before the file is read: nothing follows what a finished recording holds.
        let running = self.index.lock().expect("recordings").get(name).with_context(|| format!("no recording {name}"))?.running;
        let mut file = File::open(self.dir.join(format!("{name}.{EXTENSION}")))?;
        let size = file.metadata()?.len();
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(PART).read_to_end(&mut bytes)?;
        Ok(Part { bytes, size, running })
    }

    fn send(&self, order: Order) {
        if self.orders.as_ref().expect("open recordings").try_send(order).is_err() { self.lost.fetch_add(1, Ordering::Relaxed); }
    }
}

impl Drop for Recordings {
    fn drop(&mut self) {
        self.orders.take();
        if let Some(writer) = self.writer.take() { let _ = writer.join(); }
    }
}

fn card_path(recording: &Path) -> PathBuf { recording.with_extension("json") }

/// The cards of the recordings in `dir`. A server that crashed left its last ones as running.
fn read_cards(dir: &Path) -> std::io::Result<BTreeMap<String, Card>> {
    let mut cards = BTreeMap::new();
    for path in fs::read_dir(dir)?.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|extension| extension == EXTENSION)) {
        let Some(mut card) = fs::read(card_path(&path)).ok().and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok()) else { continue };
        card["running"] = false.into();
        if let Some(name) = card["name"].as_str() { cards.insert(name.to_owned(), Card::new(&card)); }
    }
    Ok(cards)
}

struct Open {
    path: PathBuf,
    file: File,
    bytes: u64,
    card: Value,
}

impl Open {
    fn append(&mut self, block: &[u8], card: Value, index: &Index) -> std::io::Result<()> {
        self.file.write_all(block)?;
        self.bytes += block.len() as u64;
        self.card = card;
        self.list(true, index)
    }

    /// Shows the recording's current state in lists.
    fn list(&mut self, running: bool, index: &Index) -> std::io::Result<()> {
        let name = self.path.file_stem().and_then(|name| name.to_str()).expect("a recording's name").to_owned();
        (self.card["name"], self.card["bytes"], self.card["running"]) = (name.as_str().into(), self.bytes.into(), running.into());
        let card = Card::new(&self.card);
        fs::write(card_path(&self.path), &card.json)?;
        index.lock().expect("recordings").insert(name, card);
        Ok(())
    }
}

fn write(dir: &Path, limit: u64, inbox: &Receiver<Order>, index: &Index, log: &EventLog) {
    let mut open: HashMap<u64, Open> = HashMap::new();
    let failed = |path: &Path, error: std::io::Error| {
        log.event("recording-failed", json!({"file": path.file_name().and_then(|name| name.to_str()), "error": error.to_string()}));
    };
    for order in inbox {
        match order {
            Order::Open { file, name, header } => {
                prune(dir, limit, &open, index);
                let path = dir.join(format!("{name}.{EXTENSION}"));
                match File::create(&path).and_then(|mut target| target.write_all(&header).map(|()| target)) {
                    Ok(target) => { open.insert(file, Open { path, file: target, bytes: header.len() as u64, card: json!({}) }); }
                    Err(error) => failed(&path, error),
                }
            }
            Order::Append { file, block, card } => {
                let Some(recording) = open.get_mut(&file) else { continue };
                if let Err(error) = recording.append(&block, card, index) {
                    failed(&recording.path, error);
                    let mut recording = open.remove(&file).expect("the recording");
                    let _ = recording.list(false, index);
                }
            }
            Order::Close { file } => {
                let Some(mut recording) = open.remove(&file) else { continue };
                if let Err(error) = recording.list(false, index) { failed(&recording.path, error); }
                log.event("recording-finished", json!({"file": recording.path.file_name().and_then(|name| name.to_str()), "bytes": recording.bytes}));
                prune(dir, limit, &open, index);
            }
        }
    }
}

/// Deletes the oldest finished recordings until all of them fit in `limit`. Names begin with the time.
fn prune(dir: &Path, limit: u64, open: &HashMap<u64, Open>, index: &Index) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut files: Vec<(PathBuf, u64)> = entries.flatten().map(|entry| (entry.path(), entry.metadata().map_or(0, |data| data.len())))
        .filter(|(path, _)| path.extension().is_some_and(|extension| extension == EXTENSION)).collect();
    files.sort();
    let mut total: u64 = files.iter().map(|(_, bytes)| bytes).sum();
    for (path, bytes) in files {
        if total <= limit { return; }
        if open.values().any(|recording| recording.path == path) || fs::remove_file(&path).is_err() { continue; }
        total -= bytes;
        let _ = fs::remove_file(card_path(&path));
        if let Some(name) = path.file_stem().and_then(|name| name.to_str()) { index.lock().expect("recordings").remove(name); }
    }
}

/// Where a client looked in one of its frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    pub clock: i64,
    /// 2π/65536 steps, and π/32767 steps upwards, as the client reports them.
    pub yaw: u16,
    pub pitch: i16,
}

pub fn yaw_steps(radians: f32) -> u16 {
    (radians / std::f32::consts::TAU * 65536.).round() as i32 as u16
}

/// What a recording keeps of a soldier; only what changed is written.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Pose {
    /// Centimetres.
    pub position: [i32; 3],
    pub yaw: u16,
    pub pitch: i16,
    /// 1 alive, 2 crouched, 4 sprinting, 8 sliding, 16 aiming.
    pub state: u8,
    pub health: i32,
    pub weapon: Option<Id>,
    pub clip: i32,
}

pub fn centimetres(at: [f32; 3]) -> [i32; 3] { at.map(|axis| (axis * 100.).round() as i32) }

/// What a bot is after.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Intent {
    /// The connection of the enemy it fights.
    pub target: Option<usize>,
    pub goal: Option<[f32; 3]>,
    pub role: u8,
    /// 1 waits for company, 2 falls back, 4 has its weapon up, 8 holds a spot, 16 something is in its way.
    pub state: u8,
}

pub struct Ray {
    pub origin: [f32; 3],
    pub end: [f32; 3],
    /// Whom the client says it hit, by connection, and the body part.
    pub hits: Vec<(Option<usize>, u8)>,
}

pub struct Shot {
    pub weapon: Id,
    pub rounds: u32,
    pub rays: Vec<Ray>,
}

pub struct Damage {
    pub weapon: Id,
    pub part: u8,
    pub killed: bool,
    pub burn: bool,
    pub melee: bool,
    /// By a weapon whose head hits tell something about the aim (`conduct`).
    pub aimed: bool,
    pub amount: f32,
    pub rewind: u64,
    pub origin: [f32; 3],
    pub impact: [f32; 3],
    pub victim_feet: [f32; 3],
}

pub struct Network {
    pub rtt: u64,
    pub jitter: u64,
    pub shots_over_cadence: u64,
    pub implausible_moves: u64,
}

struct Track {
    number: u32,
    /// None at the start of a block, which writes everything.
    pose: Option<Pose>,
    look: Option<Look>,
    intent: Option<Intent>,
    present: bool,
    /// The player as the recording's card shows them; bots have none.
    player: Option<Value>,
    kills: u32,
    deaths: u32,
    hits: u32,
    heads: u32,
}

/// The recording of one running match.
pub struct Recorder {
    recordings: Arc<Recordings>,
    file: u64,
    about: Value,
    complete: bool,
    started: Instant,
    block: Writer<'static>,
    block_from: u64,
    /// The time the newest record in the block belongs to.
    at: u64,
    tracks: HashMap<usize, Track>,
    /// The IDs this block has named.
    ids: HashMap<Id, u32>,
}

impl Recorder {
    /// `name` tells the match apart from others that start in the same second.
    pub fn start(recordings: Arc<Recordings>, name: &str, mut about: Value, now: Instant) -> Self {
        let utc = humantime::format_rfc3339_seconds(std::time::SystemTime::now()).to_string();
        about["started"] = utc.as_str().into();
        let text = about.to_string().into_bytes();
        let mut header = MAGIC.to_vec();
        header.extend((text.len() as u32).to_le_bytes());
        header.extend(text);
        let file = recordings.next.fetch_add(1, Ordering::Relaxed);
        recordings.send(Order::Open { file, name: format!("{}_{name}", utc.replace(':', "-")), header });
        let mut recorder = Self { recordings, file, about, complete: false, started: now, block: Writer::default(), block_from: 0, at: 0, tracks: HashMap::new(), ids: HashMap::new() };
        recorder.block.uint(0);
        recorder
    }

    /// Dates the records that follow. Starts a new block when the current one is full.
    pub fn at(&mut self, now: Instant) {
        let at = (now.saturating_duration_since(self.started).as_millis() as u64).max(self.at);
        if at >= self.block_from + BLOCK_MS {
            self.finish_block();
            (self.block_from, self.at) = (at, at);
            self.block.uint(at as u32);
        } else if at > self.at {
            self.block.uint(kind::TIME);
            self.block.uint((at - self.at) as u32);
            self.at = at;
        }
    }

    fn finish_block(&mut self) {
        let block = std::mem::take(&mut self.block).into_bytes();
        let mut framed = Vec::with_capacity(block.len() + 4);
        framed.extend((block.len() as u32).to_le_bytes());
        framed.extend(block);
        self.recordings.send(Order::Append { file: self.file, block: framed, card: self.card() });
        self.ids.clear();
        for track in self.tracks.values_mut() { (track.pose, track.look, track.intent) = (None, None, None); }
    }

    fn card(&self) -> Value {
        let mut card = self.about.clone();
        let mut tracks: Vec<&Track> = self.tracks.values().collect();
        tracks.sort_by_key(|track| track.number);
        (card["seconds"], card["complete"]) = ((self.at / 1000).into(), self.complete.into());
        card["bots"] = tracks.iter().filter(|track| track.player.is_none()).count().into();
        card["players"] = tracks.iter().filter_map(|track| {
            let mut player = track.player.clone()?;
            (player["kills"], player["deaths"], player["hits"], player["heads"]) = (track.kills.into(), track.deaths.into(), track.hits.into(), track.heads.into());
            Some(player)
        }).collect();
        card
    }

    /// The match ended by its rules; without this the recording counts as cut off.
    pub fn completed(&mut self) { self.complete = true; }

    pub fn seconds(&self) -> u32 { (self.at / 1000).min(u64::from(u32::MAX)) as u32 }

    fn id(&mut self, id: Id) {
        if let Some(&index) = self.ids.get(&id) { return self.block.uint(index); }
        self.ids.insert(id, self.ids.len() as u32 + 1);
        self.block.uint(0);
        self.block.raw(&id.low.to_be_bytes());
        self.block.raw(&id.high.to_be_bytes());
    }

    fn point(&mut self, at: [i32; 3], from: [i32; 3]) {
        for axis in 0..3 { self.block.int(at[axis].wrapping_sub(from[axis])); }
    }

    /// A soldier's number, 0 for one the recording does not know.
    fn number(&self, conn: usize) -> u32 { self.tracks.get(&conn).map_or(0, |track| track.number) }

    pub fn event(&mut self, event: &Value) {
        self.block.uint(kind::EVENT);
        self.block.string(&event.to_string());
    }

    pub fn knows(&self, conn: usize) -> bool { self.tracks.contains_key(&conn) }

    pub fn join(&mut self, conn: usize, mut about: Value) {
        let number = self.tracks.len() as u32 + 1;
        let player = about["bot"].is_null().then(|| json!({"name": about["name"], "profile": about["profile"], "team": about["team"], "flags": []}));
        self.tracks.insert(conn, Track { number, pose: None, look: None, intent: None, present: true, player, kills: 0, deaths: 0, hits: 0, heads: 0 });
        (about["type"], about["soldier"]) = ("join".into(), number.into());
        self.event(&about);
    }

    /// Writes an event about a soldier.
    pub fn about(&mut self, conn: usize, kind: &str, mut event: Value) {
        (event["type"], event["soldier"]) = (kind.into(), self.number(conn).into());
        self.event(&event);
    }

    /// What the anti-cheat noticed about a player so far.
    pub fn flags(&mut self, conn: usize, flags: Value) {
        if let Some(player) = self.tracks.get_mut(&conn).and_then(|track| track.player.as_mut()) { player["flags"] = flags.clone(); }
        self.about(conn, "flags", json!({"flags": flags}));
    }

    /// Notes the soldiers that left since the last call.
    pub fn present(&mut self, conns: impl Iterator<Item = usize> + Clone) {
        let gone: Vec<usize> = self.tracks.iter().filter(|(conn, track)| track.present && !conns.clone().any(|there| there == **conn))
            .map(|(&conn, _)| conn).collect();
        for conn in gone {
            self.tracks.get_mut(&conn).expect("a known soldier").present = false;
            self.about(conn, "leave", json!({}));
        }
    }

    pub fn pose(&mut self, conn: usize, pose: Pose) {
        let Some(track) = self.tracks.get_mut(&conn) else { return };
        let (number, known) = (track.number, track.pose.replace(pose));
        let from = known.unwrap_or_default();
        let changed = |differs: bool, bit: u32| if known.is_none() || differs { bit } else { 0 };
        let mask = changed(pose.position != from.position, 1) | changed((pose.yaw, pose.pitch) != (from.yaw, from.pitch), 2)
            | changed(pose.state != from.state, 4) | changed(pose.health != from.health, 8)
            | changed(pose.weapon != from.weapon, 16) | changed(pose.clip != from.clip, 32);
        if mask == 0 { return; }
        self.block.uint(kind::POSE);
        self.block.uint(number);
        self.block.uint(mask);
        if mask & 1 != 0 { self.point(pose.position, from.position); }
        if mask & 2 != 0 {
            self.block.int(i32::from(pose.yaw.wrapping_sub(from.yaw) as i16));
            self.block.int(i32::from(pose.pitch) - i32::from(from.pitch));
        }
        if mask & 4 != 0 { self.block.byte(pose.state); }
        if mask & 8 != 0 { self.block.int(pose.health); }
        if mask & 16 != 0 { self.id(pose.weapon.unwrap_or(Id::NULL)); }
        if mask & 32 != 0 { self.block.int(pose.clip); }
    }

    /// Every view direction a client reported since the last call.
    pub fn looks(&mut self, conn: usize, looks: &[Look]) {
        let Some(track) = self.tracks.get_mut(&conn).filter(|_| !looks.is_empty()) else { return };
        let mut from = track.look.unwrap_or(Look { clock: 0, yaw: 0, pitch: 0 });
        track.look = looks.last().copied();
        let number = track.number;
        self.block.uint(kind::AIM);
        self.block.uint(number);
        self.block.uint(looks.len() as u32);
        for &look in looks {
            self.block.i64(look.clock - from.clock);
            self.block.int(i32::from(look.yaw.wrapping_sub(from.yaw) as i16));
            self.block.int(i32::from(look.pitch) - i32::from(from.pitch));
            from = look;
        }
    }

    pub fn shot(&mut self, conn: usize, shot: &Shot) {
        self.block.uint(kind::SHOT);
        self.block.uint(self.number(conn));
        self.id(shot.weapon);
        self.block.uint(shot.rounds);
        self.block.uint(shot.rays.len() as u32);
        let (mut origin, mut end) = ([0; 3], [0; 3]);
        for ray in &shot.rays {
            let next = (centimetres(ray.origin), centimetres(ray.end));
            self.point(next.0, origin);
            self.point(next.1, end);
            (origin, end) = next;
            self.block.uint(ray.hits.len() as u32);
            for &(victim, part) in &ray.hits {
                self.block.uint(victim.map_or(0, |victim| self.number(victim)));
                self.block.byte(part);
            }
        }
    }

    pub fn damage(&mut self, shooter: usize, victim: usize, damage: &Damage) {
        if damage.killed && let Some(track) = self.tracks.get_mut(&victim) { track.deaths += 1; }
        if shooter != victim && let Some(track) = self.tracks.get_mut(&shooter) {
            track.kills += u32::from(damage.killed);
            track.hits += u32::from(damage.aimed);
            track.heads += u32::from(damage.aimed && damage.part == crate::content::TargetPart::Head as u8);
        }
        self.block.uint(kind::DAMAGE);
        self.block.uint(self.number(shooter));
        self.block.uint(self.number(victim));
        self.id(damage.weapon);
        self.block.byte(damage.part);
        self.block.byte(u8::from(damage.killed) | u8::from(damage.burn) << 1 | u8::from(damage.melee) << 2 | u8::from(damage.aimed) << 3);
        self.block.uint((damage.amount.max(0.) * 10.).round() as u32);
        self.block.uint(damage.rewind as u32);
        let origin = centimetres(damage.origin);
        self.point(origin, [0; 3]);
        self.point(centimetres(damage.impact), origin);
        self.point(centimetres(damage.victim_feet), origin);
    }

    /// A hit the shooter's client reported and the server's checks doubt.
    pub fn refused(&mut self, shooter: usize, victim: usize, weapon: Id, reason: &str, origin: [f32; 3], impact: [f32; 3]) {
        self.block.uint(kind::REFUSED);
        self.block.uint(self.number(shooter));
        self.block.uint(self.number(victim));
        self.id(weapon);
        self.block.string(reason);
        let origin = centimetres(origin);
        self.point(origin, [0; 3]);
        self.point(centimetres(impact), origin);
    }

    pub fn intent(&mut self, conn: usize, intent: Intent) {
        // Decimetres are enough for a goal, and drifting ones would be written every time.
        let intent = Intent { goal: intent.goal.map(|goal| goal.map(|axis| (axis * 10.).round())), ..intent };
        let Some(track) = self.tracks.get_mut(&conn).filter(|track| track.intent != Some(intent)) else { return };
        track.intent = Some(intent);
        let (number, target) = (track.number, intent.target.map_or(0, |target| self.number(target)));
        self.block.uint(kind::INTENT);
        self.block.uint(number);
        self.block.uint(target);
        self.block.byte(intent.role);
        self.block.byte(intent.state | if intent.goal.is_some() { 128 } else { 0 });
        if let Some(goal) = intent.goal { self.point(goal.map(|axis| axis as i32), [0; 3]); }
    }

    pub fn network(&mut self, conn: usize, network: &Network) {
        self.block.uint(kind::NETWORK);
        self.block.uint(self.number(conn));
        for value in [network.rtt, network.jitter, network.shots_over_cadence, network.implausible_moves] { self.block.uint(value as u32); }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let lost = self.recordings.lost.load(Ordering::Relaxed);
        if lost != 0 { self.event(&json!({"type": "lost-blocks", "process": lost})); }
        self.finish_block();
        self.recordings.send(Order::Close { file: self.file });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn directory(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bc-recording-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn files(dir: &Path) -> Vec<PathBuf> {
        let mut files: Vec<PathBuf> = fs::read_dir(dir).unwrap().flatten().map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == EXTENSION)).collect();
        files.sort();
        files
    }

    #[test]
    fn a_recording_is_a_header_and_blocks_that_stand_alone() {
        let dir = directory("blocks");
        let recordings = Arc::new(Recordings::open(dir.clone(), u64::MAX, EventLog::open(&dir).unwrap()).unwrap());
        let start = Instant::now();
        let mut recorder = Recorder::start(recordings.clone(), "arena", json!({"map": "arena"}), start);
        recorder.join(7, json!({"name": "Player"}));
        let pose = Pose { position: [100, 200, -300], health: 100, state: 1, ..Pose::default() };
        recorder.pose(7, pose);
        let before = recorder.block.len();
        recorder.pose(7, pose);
        assert_eq!(recorder.block.len(), before, "an unchanged soldier costs nothing");
        recorder.at(start + Duration::from_millis(BLOCK_MS));
        let before = recorder.block.len();
        recorder.pose(7, pose);
        assert!(recorder.block.len() > before, "a new block names everything again");
        drop(recorder);
        drop(recordings);
        let bytes = fs::read(&files(&dir)[0]).unwrap();
        assert!(bytes.starts_with(MAGIC));
        let mut at = 12 + u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let mut blocks = 0;
        while at < bytes.len() {
            at += 4 + u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
            blocks += 1;
        }
        assert_eq!((at, blocks), (bytes.len(), 2));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_oldest_recordings_make_room() {
        let dir = directory("prune");
        fs::create_dir_all(&dir).unwrap();
        for day in 1..=4 { fs::write(dir.join(format!("2026-01-0{day}.{EXTENSION}")), [0; 100]).unwrap(); }
        fs::write(dir.join("gameserver.ndjson"), [0; 1000]).unwrap();
        fs::write(dir.join("2026-01-01.json"), "{}").unwrap();
        prune(&dir, 250, &HashMap::new(), &Index::default());
        assert!(!dir.join("2026-01-01.json").exists());
        assert_eq!(files(&dir), ["2026-01-03.bcrec", "2026-01-04.bcrec"].map(|name| dir.join(name)));
        assert!(dir.join("gameserver.ndjson").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recordings_are_found_by_player_and_read_in_parts() {
        let dir = directory("find");
        let log = EventLog::open(&dir).unwrap();
        let recordings = Arc::new(Recordings::open(dir.clone(), u64::MAX, log.clone()).unwrap());
        let start = Instant::now();
        let mut recorder = Recorder::start(recordings.clone(), "arena", json!({"map": "arena", "mode": "tdm"}), start);
        recorder.join(7, json!({"name": "Some One", "profile": "p-7", "team": "alpha", "bot": null}));
        recorder.join(8, json!({"name": "[BOT] Else", "profile": "p-8", "team": "bravo", "bot": "medium"}));
        let hit = Damage { weapon: Id::NULL, part: 0, killed: true, burn: false, melee: false, aimed: true, amount: 100., rewind: 0,
            origin: [0.; 3], impact: [0.; 3], victim_feet: [0.; 3] };
        recorder.damage(7, 8, &hit);
        recorder.flags(7, json!([{"kind": "headshots"}]));
        recorder.at(start + Duration::from_millis(BLOCK_MS));
        while recordings.find("some one").as_array().unwrap().is_empty() { std::thread::yield_now(); }
        assert_eq!(recordings.live()[0]["players"][0]["profile"], "p-7", "a running match is listed");
        recorder.completed();
        drop(recorder);
        drop(recordings);
        let recordings = Recordings::open(dir.clone(), u64::MAX, log).unwrap();
        let found = recordings.find("some one");
        let player = &found[0]["players"][0];
        assert_eq!((&found[0]["running"], &found[0]["complete"], &found[0]["bots"]), (&json!(false), &json!(true), &json!(1)));
        assert_eq!((&player["kills"], &player["hits"], &player["heads"], &player["flags"][0]["kind"]), (&json!(1), &json!(1), &json!(1), &json!("headshots")));
        assert_eq!(recordings.find("else"), json!([]), "bots are not searched");
        let name = found[0]["name"].as_str().unwrap();
        let whole = recordings.read(name, 0).unwrap();
        assert_eq!((whole.size, whole.size, whole.running), (whole.bytes.len() as u64, found[0]["bytes"].as_u64().unwrap(), false));
        assert_eq!(recordings.read(name, whole.size - 3).unwrap().bytes, whole.bytes[whole.bytes.len() - 3..]);
        assert_eq!(recordings.live(), json!([]));
        assert!(recordings.read(&format!("../{}/{name}", dir.file_name().unwrap().to_str().unwrap()), 0).is_err());
        drop(recordings);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn view_steps_wrap_around() {
        assert_eq!(yaw_steps(0.), 0);
        assert_eq!(yaw_steps(-std::f32::consts::FRAC_PI_2), 49152);
        assert_eq!(yaw_steps(std::f32::consts::TAU), 0);
    }
}
