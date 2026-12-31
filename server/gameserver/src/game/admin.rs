//! Admin commands that run in the world task, which owns the player's world state and ID table.

use std::time::Duration;

use anyhow::{Context, bail, ensure};
use serde_json::{Value, json};

use crate::build::Build;
use crate::content::Spawn;
use crate::wire::{Id, IdTable, Writer, hex};

use super::{Member, Mirror};
use super::events;
use super::team::Team;

/// An event field, written as the native serializers write that type.
#[derive(Debug, Clone, PartialEq)]
pub enum Field {
    /// An index into the session's ID table.
    Index(u32),
    /// A GUID, announced first when the session's table lacks it.
    Guid(Id),
    Uint(u32),
    Int(i32),
    U16(u16),
    U64(u64),
    I64(i64),
    Float(f32),
    Vec3([f32; 3]),
    /// Consecutive booleans share a byte.
    Bool(bool),
    Text(String),
    Hex(Vec<u8>),
}

/// Which bot(s) in a match a `botctl` command targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotTarget {
    All,
    Team(Team),
    Conn(usize),
    Name(String),
}

/// An action run by `botctl` on one or more bots in a match.
#[derive(Debug, Clone, PartialEq)]
pub enum BotAction {
    List,
    Player(Box<Command>),
    Mode(super::bots::ControlMode),
    Move([f32; 3]),
    Use(super::bots::ForceUse),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    State,
    Playlists(Vec<super::playlists::Definition>),
    Team(Option<Team>),
    TeamSync,
    /// A named event (a build.json `events` key) or a delimiter, and its fields.
    Event { event: String, fields: Vec<Field> },
    Health(i32),
    Godmode(bool),
    /// Reserve ammunition that never runs out.
    InfiniteAmmo(bool),
    /// Infinite ammunition for every bot of the session's match.
    BotAmmo(bool),
    /// A player command (kit, unlimited, charge, refill, heal, health, spawn) run on every bot of the session's match.
    Bots(Box<Command>),
    /// Adds this many bots to the session's match, or removes them if negative.
    AddBots(i32),
    /// Inspect or control one or more bots in the session's match.
    BotControl { target: BotTarget, action: BotAction },
    /// Faction, ability and optionally weapons or gadget (`none` removes it); respawns the player.
    Kit { faction: i32, ability: Option<Id>, primary: Option<Id>, secondary: Option<Id>, gadget: Option<Option<Id>> },
    FastMatch,
    Kill,
    Heal,
    /// Sets the ultimate meter, 2000 when full.
    Charge(i32),
    /// Refills the magazines of weapons not reloading, reserve ammunition and the gadget.
    Refill,
    /// Gives a match player Practice's refills: abilities and ultimates are ready again right after each use.
    Unlimited(bool),
    /// Respawns the player, at the Practice entry spawn unless a position is given.
    Spawn(Option<Spawn>),
    TimeLeft(Duration),
    /// The running match's Alpha and Bravo scores.
    Score(i32, i32),
    /// Shows a stand-in for another player with this agent kind, beside the Practice entry unless a
    /// position is given.
    Bot(i32, Option<Spawn>),
    /// Shows a stand-in beside the Practice entry that replays the player's own input this far
    /// from them.
    Mirror([f32; 3]),
    /// Grants the other players' soldiers in this player's view their loadout again.
    Redress,
}

impl Command {
    /// Parses a game command's verb and arguments; None for verbs that are not game commands.
    pub fn parse(verb: &str, args: &[&str]) -> anyhow::Result<Option<Self>> {
        Ok(Some(match (verb, args) {
            ("state", []) => Self::State,
            ("godmode", ["on"]) => Self::Godmode(true),
            ("godmode", ["off"]) => Self::Godmode(false),
            ("ammo", ["on"]) => Self::InfiniteAmmo(true),
            ("ammo", ["off"]) => Self::InfiniteAmmo(false),
            ("botammo", ["on"]) => Self::BotAmmo(true),
            ("botammo", ["off"]) => Self::BotAmmo(false),
            ("addbots", [change]) => {
                let most = 2 * super::match_world::TEAM_LIMIT as i32;
                let change = change.parse::<i32>().ok().filter(|change| *change != 0 && (-most..=most).contains(change))
                    .with_context(|| format!("addbots takes a whole number from -{most} to {most}, not 0"))?;
                Self::AddBots(change)
            }
            ("bots", [verb, args @ ..]) => {
                let command = Self::parse(verb, args)?.with_context(|| format!("unknown command {verb:?}; see help"))?;
                ensure!(matches!(command, Self::Kit { .. } | Self::Unlimited(_) | Self::Charge(_) | Self::Refill | Self::Heal | Self::Health(_) | Self::Spawn(_)),
                    "bots runs kit, unlimited, charge, refill, heal, health or spawn");
                Self::Bots(Box::new(command))
            }
            ("botctl", ["list"]) => Self::BotControl { target: BotTarget::All, action: BotAction::List },
            ("botctl", [target, action, rest @ ..]) => {
                let target = if target.eq_ignore_ascii_case("all") {
                    BotTarget::All
                } else if target.eq_ignore_ascii_case("alpha") {
                    BotTarget::Team(Team::Alpha)
                } else if target.eq_ignore_ascii_case("bravo") {
                    BotTarget::Team(Team::Bravo)
                } else if let Ok(conn) = target.parse::<usize>() {
                    BotTarget::Conn(conn)
                } else {
                    BotTarget::Name((*target).to_owned())
                };
                let action = match (*action, rest) {
                    ("mode", ["auto"]) => BotAction::Mode(super::bots::ControlMode::Auto),
                    ("mode", ["hold"]) => BotAction::Mode(super::bots::ControlMode::Hold),
                    ("mode", ["passive"]) => BotAction::Mode(super::bots::ControlMode::Passive),
                    ("mode", ["combat"]) => BotAction::Mode(super::bots::ControlMode::Combat),
                    ("move", [x, y, z]) => BotAction::Move([finite(x)?, finite(y)?, finite(z)?]),
                    ("use", ["ability"]) => BotAction::Use(super::bots::ForceUse::Ability),
                    ("use", ["ultimate"]) => BotAction::Use(super::bots::ForceUse::Ultimate),
                    ("use", ["gadget"]) => BotAction::Use(super::bots::ForceUse::Gadget),
                    (verb, args) => {
                        let command = Self::parse(verb, args)?.with_context(|| format!("unknown botctl action {verb:?}"))?;
                        ensure!(matches!(command, Self::Kit { .. } | Self::Unlimited(_) | Self::Charge(_) | Self::Refill
                            | Self::Heal | Self::Health(_) | Self::Spawn(_) | Self::Godmode(_) | Self::Kill),
                            "botctl runs list, mode, move, use, kit, unlimited, charge, refill, heal, health, spawn, godmode or kill");
                        BotAction::Player(Box::new(command))
                    }
                };
                Self::BotControl { target, action }
            }
            ("fastmatch", []) => Self::FastMatch,
            ("kit", [faction, options @ ..]) => {
                let faction = faction.parse().context("kit takes a faction number first")?;
                let (mut ability, mut primary, mut secondary, mut gadget) = (None, None, None, None);
                for option in options {
                    let (key, value) = option.split_once('=').with_context(|| format!("kit option {option:?} needs key=GUID"))?;
                    let guid = || Id::from_guid(value).with_context(|| format!("kit option {option:?}"));
                    match key {
                        "ability" => ability = Some(guid()?),
                        "primary" => primary = Some(guid()?),
                        "secondary" => secondary = Some(guid()?),
                        "gadget" => gadget = Some(if value == "none" { None } else { Some(guid()?) }),
                        _ => bail!("kit options are ability, primary, secondary and gadget"),
                    }
                }
                Self::Kit { faction, ability, primary, secondary, gadget }
            }
            ("team", ["alpha"]) => Self::Team(Some(Team::Alpha)),
            ("team", ["bravo"]) => Self::Team(Some(Team::Bravo)),
            ("team", ["none"]) => Self::Team(None),
            ("teamsync", []) => Self::TeamSync,
            ("ev", [event, fields @ ..]) => Self::Event {
                event: (*event).to_owned(),
                fields: fields.iter().map(|field| Field::parse(field)).collect::<anyhow::Result<_>>()?,
            },
            ("health", [value]) => {
                let health = value.parse::<i32>().ok().filter(|health| (0..=100_000).contains(health))
                    .context("health must be a whole number from 0 to 100000")?;
                Self::Health(health)
            }
            ("kill", []) => Self::Kill,
            ("heal", []) => Self::Heal,
            ("charge", []) => Self::Charge(2000),
            ("charge", [value]) => {
                let charge: i32 = value.parse().context("charge must be a number")?;
                ensure!((0..=2000).contains(&charge), "charge must be 0 to 2000");
                Self::Charge(charge)
            }
            ("refill", []) => Self::Refill,
            ("unlimited", ["on"]) => Self::Unlimited(true),
            ("unlimited", ["off"]) => Self::Unlimited(false),
            ("spawn", []) => Self::Spawn(None),
            ("spawn", [x, y, z, heading @ ..]) if heading.len() <= 1 => Self::Spawn(Some(position(x, y, z, heading)?)),
            ("mirror", []) => Self::Mirror([3.0, 0.0, 0.0]),
            ("mirror", [x, y, z]) => Self::Mirror([finite(x)?, finite(y)?, finite(z)?]),
            ("redress", []) => Self::Redress,
            ("bot", [role, place @ ..]) if matches!(place.len(), 0 | 3 | 4) => {
                let role = role.parse::<i32>().ok().filter(|role| (0..=7).contains(role)).context("the agent kind is a number from 0 to 7")?;
                Self::Bot(role, match place { [x, y, z, heading @ ..] => Some(position(x, y, z, heading)?), _ => None })
            }
            ("score", [alpha, bravo]) => {
                let score = |value: &str| value.parse::<i32>().ok().filter(|score| (0..=100_000).contains(score))
                    .context("scores are whole numbers from 0 to 100000");
                Self::Score(score(alpha)?, score(bravo)?)
            }
            ("timeleft", [seconds]) => {
                let seconds = seconds.parse::<u64>().ok().filter(|seconds| (1..=86_400).contains(seconds))
                    .context("timeleft takes whole seconds from 1 to 86400")?;
                Self::TimeLeft(Duration::from_secs(seconds))
            }
            ("godmode" | "ammo" | "botammo" | "addbots" | "bots" | "botctl" | "fastmatch" | "kit" | "state" | "team" | "teamsync" | "ev" | "health" | "kill" | "heal" | "charge" | "refill" | "unlimited" | "spawn" | "timeleft" | "score" | "bot" | "mirror" | "redress", _) => bail!("wrong arguments for {verb}; see help"),
            _ => return Ok(None),
        }))
    }
}

impl Field {
    /// `kind:value` with kind id (table index), guid, u, i, u16, u64, i64, f, v (x,y,z), b (0/1),
    /// s (text) or hex.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let (kind, value) = text.split_once(':').with_context(|| format!("field {text:?} needs kind:value"))?;
        let field = || format!("field {text:?}");
        Ok(match kind {
            "id" => Self::Index(value.parse().with_context(field)?),
            "guid" => Self::Guid(Id::from_guid(value).with_context(field)?),
            "u" => Self::Uint(value.parse().with_context(field)?),
            "i" => Self::Int(value.parse().with_context(field)?),
            "u16" => Self::U16(value.parse().with_context(field)?),
            "u64" => Self::U64(value.parse().with_context(field)?),
            "i64" => Self::I64(value.parse().with_context(field)?),
            "f" => Self::Float(finite(value)?),
            "v" => {
                let coordinates: Vec<f32> = value.split(',').map(finite).collect::<anyhow::Result<_>>()?;
                Self::Vec3(coordinates.try_into().ok().with_context(|| format!("{} needs x,y,z", field()))?)
            }
            "b" => match value {
                "0" | "false" => Self::Bool(false),
                "1" | "true" => Self::Bool(true),
                _ => bail!("{} must be 0 or 1", field()),
            },
            "s" => Self::Text(value.to_owned()),
            "hex" => Self::Hex(hex::decode(value).with_context(field)?),
            _ => bail!("unknown field kind {kind:?}"),
        })
    }
}

/// The client rejects non-finite floats.
fn position(x: &str, y: &str, z: &str, heading: &[&str]) -> anyhow::Result<Spawn> {
    Ok(Spawn { position: [finite(x)?, finite(y)?, finite(z)?], angle: heading.first().map_or(Ok(0.0), |heading| finite(heading))? })
}

fn finite(text: &str) -> anyhow::Result<f32> {
    text.parse::<f32>().ok().filter(|value| value.is_finite()).with_context(|| format!("{text:?} is not a finite number"))
}

fn delimiter(build: &Build, event: &str) -> anyhow::Result<u16> {
    if let Ok(delimiter) = event.parse::<u16>() {
        return Ok(delimiter);
    }
    build.events.named().into_iter().find(|(name, _)| name.eq_ignore_ascii_case(event)).map(|(_, delimiter)| delimiter)
        .with_context(|| format!("{} has no event named {event}", build.name))
}

/// The event message with the announcement of any GUID the session's table lacks.
fn event(build: &Build, ids: &mut IdTable, event: &str, fields: &[Field]) -> anyhow::Result<Vec<u8>> {
    let delimiter = delimiter(build, event)?;
    for field in fields {
        if let Field::Index(index) = field {
            ensure!(*index < ids.next_index(), "ID table index {index} is not announced");
        }
    }
    let guids: Vec<Id> = fields.iter().filter_map(|field| match field { Field::Guid(id) => Some(*id), _ => None }).collect();
    let mut frames = events::announce(build, ids, &guids);
    let mut w = Writer::with_ids(ids);
    for field in fields {
        match field {
            Field::Index(index) => w.uint(*index),
            Field::Guid(id) => w.id(*id),
            Field::Uint(value) => w.uint(*value),
            Field::Int(value) => w.int(*value),
            Field::U16(value) => w.u16(*value),
            Field::U64(value) => w.u64(*value),
            Field::I64(value) => w.i64(*value),
            Field::Float(value) => w.float(*value),
            Field::Vec3(vector) => vector.iter().for_each(|&coordinate| w.float(coordinate)),
            Field::Bool(value) => w.boolean(*value),
            Field::Text(text) => w.string(text),
            Field::Hex(bytes) => w.raw(bytes),
        }
    }
    frames.extend(w.into_message(delimiter));
    Ok(frames)
}

impl Member {
    pub fn admin(&mut self, command: &Command, server_clock: u64) -> anyhow::Result<(Value, Vec<u8>)> {
        if let Command::Playlists(definitions) = command {
            ensure!(self.world.kind == super::world::WorldKind::Menu, "only menu sessions receive playlists");
            let effective = self.lobby.menu(definitions);
            let lists = super::playlists::offered(&effective);
            let mut frames = events::announce(self.build, &mut self.ids, &super::playlists::ids(&lists));
            frames.extend(super::playlists::event(self.build.events.playlists, self.build.codec, &lists, &self.ids));
            self.playlists.clone_from(definitions);
            return Ok((json!({"playlists": lists.len()}), frames));
        }
        let Member { build, ids, gameplay: practice, in_game_since, session_ends_at, bots, mirror, remotes, team, ready, .. } = self;
        if let Command::State = command {
            return Ok((json!({"build": build.name, "idTableSize": ids.next_index(), "team": team, "ready": ready,
                "practice": practice.as_ref().map(|practice| practice.admin_state())}), Vec::new()));
        }
        if let Command::Event { event: name, fields } = command {
            let frames = event(build, ids, name, fields)?;
            return Ok((json!({"bytes": frames.len()}), frames));
        }
        let practice = practice.as_mut().context("only a gameplay world has a player to change")?;
        let frames = match command {
            Command::Team(_) | Command::TeamSync | Command::Score(..) | Command::BotAmmo(_) | Command::AddBots(_) | Command::Bots(_) | Command::BotControl { .. } => unreachable!("the instance handles world commands"),
            Command::FastMatch => bail!("fastmatch requires a match world"),
            Command::Godmode(enabled) => { practice.player.godmode = *enabled; Vec::new() }
            Command::InfiniteAmmo(enabled) => practice.player.set_infinite_ammo(build, *enabled, ids),
            Command::Kit { faction, ability, primary, secondary, gadget } => {
                let content = crate::content::get();
                let data = content.faction(*faction).with_context(|| format!("unknown faction {faction}"))?;
                let ability = ability.or(data.abilities.first().copied()).context("the faction has no ability")?;
                let held = practice.player.loadout_contents.clone();
                let loadout = if primary.is_some() || secondary.is_some() || gadget.is_some() {
                    let held = held.context("the player has no loadout yet to change")?;
                    let weapon = |item: &Option<Id>, held: &crate::content::LoadoutWeapon| {
                        if let Some(item) = item {
                            ensure!(content.ammo(*item).is_some() && content.ability(*item).is_none(), "{} is not a weapon with ammunition data", item.to_guid());
                            Ok(crate::content::LoadoutWeapon { item_type: *item, modifiers: Vec::new() })
                        } else { Ok(held.clone()) }
                    };
                    let gadget = match gadget {
                        Some(Some(item)) => {
                            ensure!(content.ammo(*item).is_some(), "{} is not a gadget with ammunition data", item.to_guid());
                            Some(*item)
                        }
                        Some(None) => None,
                        None => held.gadget,
                    };
                    Some(crate::content::Loadout { id: Id::NULL, primary: weapon(primary, &held.primary)?,
                        secondary: weapon(secondary, &held.secondary)?, gadget })
                } else { None };
                practice.player.admin_kit(*faction, ability, loadout)?;
                let spawn = practice.respawn_at.take().unwrap_or(practice.spawn);
                practice.respawn(build, spawn, ids, server_clock)?
            }
            Command::Health(health) => practice.player.admin_health(build, *health, ids, server_clock)?,
            Command::Kill => practice.player.admin_health(build, 0, ids, server_clock)?,
            Command::Heal => practice.player.admin_heal(build, ids, server_clock)?,
            Command::Charge(charge) => {
                practice.player.playing()?;
                practice.player.abilities.admin_charge(build, &practice.player.inventory, *charge, ids)?
            }
            Command::Refill => practice.player.admin_refill(build, ids)?,
            Command::Unlimited(on) => practice.set_unlimited(build, *on, ids)?,
            Command::Spawn(spawn) => {
                let spawn = spawn.or(practice.respawn_at.take()).unwrap_or(practice.spawn);
                practice.respawn(build, spawn, ids, server_clock)?
            }
            Command::TimeLeft(time_left) => {
                let started = in_game_since.context("the session's match has not started")?;
                let frames = practice.admin_time_left(build, *time_left, Duration::from_millis(server_clock.saturating_sub(started)))?;
                *session_ends_at = Some(server_clock + time_left.as_millis() as u64);
                frames
            }
            Command::Bot(role, spawn) => {
                practice.player.playing()?;
                let entry = practice.spawn;
                let beside = Spawn { position: [entry.position[0] - 10.0, entry.position[1], entry.position[2] - 3.0], angle: entry.angle };
                *bots += 1;
                super::remote_player::bot(build, *bots, *role, spawn.unwrap_or(beside), -1, ids, server_clock)?.1
            }
            Command::Mirror(offset) => {
                practice.player.playing()?;
                let entry = practice.spawn;
                let beside = Spawn { position: [entry.position[0] - 10.0, entry.position[1], entry.position[2] - 3.0], angle: entry.angle };
                *bots += 1;
                // The mirror's playback starts after the player's newest input.
                let sequence = practice.player.input.context("the player has sent no input yet")?.sequence;
                let (entity, frames, inventory) = super::remote_player::bot(build, *bots, super::npc::PLAYER_ROLE, beside, sequence, ids,
                    server_clock)?;
                *mirror = Some(Mirror { entity, relayed: Some(sequence), playback: super::input::Playback::after(sequence), offset: *offset,
                    inventory });
                frames
            }
            Command::Redress => {
                let mut frames = Vec::new();
                for remote in remotes.values_mut().flatten() {
                    frames.extend(remote.redress(build, ids)?);
                }
                frames
            }
            Command::State | Command::Event { .. } | Command::Playlists(_) => unreachable!("answered above"),
        };
        Ok((json!({"bytes": frames.len()}), frames))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{FrameReader, Message};

    fn messages(frames: &[u8]) -> Vec<Message> {
        let mut reader = FrameReader::default();
        reader.push(frames);
        std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect()
    }

    #[test]
    fn bots_are_added_and_removed_by_a_signed_count() {
        assert_eq!(Command::parse("addbots", &["1"]).unwrap(), Some(Command::AddBots(1)));
        assert_eq!(Command::parse("addbots", &["-128"]).unwrap(), Some(Command::AddBots(-128)));
        for args in [&[][..], &["0"], &["129"], &["x"], &["1", "2"]] { assert!(Command::parse("addbots", args).is_err(), "{args:?}"); }
    }

    #[test]
    fn named_events_use_each_builds_delimiter_and_announce_new_guids() {
        let fields = [Field::parse("guid:2736EF8C5E72F0C50003224BF99271FD").unwrap(), Field::parse("b:1").unwrap(),
            Field::parse("b:1").unwrap(), Field::parse("f:1.5").unwrap()];
        for build in [season2(), season3()] {
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER]);
            let sent = messages(&event(build, &mut ids, "healthSnapshot", &fields).unwrap());
            assert_eq!(sent.iter().map(|message| message.opcode).collect::<Vec<_>>(), [build.events.id_table, build.events.health_snapshot]);
            // Index 2, two packed booleans, then the float.
            assert_eq!(hex::encode(&sent[1].body), "02030000c03f");
            let again = messages(&event(build, &mut ids, "HEALTHSNAPSHOT", &fields).unwrap());
            assert_eq!(again.len(), 1, "an announced GUID is not announced again");
        }
    }

    #[test]
    fn invalid_fields_and_unknown_events_are_rejected() {
        for text in ["f:NaN", "f:inf", "v:1,2", "b:2", "u:-1", "guid:12", "x:1", "hex:abc", "nokind"] {
            assert!(Field::parse(text).is_err(), "{text}");
        }
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL]);
        assert!(event(season3(), &mut ids, "noSuchEvent", &[]).is_err());
        assert!(event(season3(), &mut ids, "17", &[Field::Index(1)]).is_err(), "index 1 was never announced");
        assert_eq!(messages(&event(season3(), &mut ids, "17", &[Field::Index(0)]).unwrap())[0].opcode, 17);
    }

    #[test]
    fn kit_takes_a_faction_and_named_options() {
        let guid = "2736EF8C5E72F0C50003224BF99271FD";
        let id = Id::from_guid(guid).unwrap();
        assert_eq!(Command::parse("kit", &["5"]).unwrap(), Some(Command::Kit { faction: 5, ability: None, primary: None, secondary: None, gadget: None }));
        assert_eq!(Command::parse("kit", &["5", &format!("ability={guid}"), &format!("primary={guid}"), "gadget=none"]).unwrap(),
            Some(Command::Kit { faction: 5, ability: Some(id), primary: Some(id), secondary: None, gadget: Some(None) }));
        assert!(Command::parse("kit", &[]).is_err());
        assert!(Command::parse("kit", &["x"]).is_err());
        assert!(Command::parse("kit", &["5", "bogus=1"]).is_err());
    }

    #[test]
    fn commands_validate_their_arguments() {
        assert_eq!(Command::parse("spawn", &["1", "2", "3"]).unwrap(),
            Some(Command::Spawn(Some(Spawn { position: [1.0, 2.0, 3.0], angle: 0.0 }))));
        assert_eq!(Command::parse("timeleft", &["600"]).unwrap(), Some(Command::TimeLeft(Duration::from_secs(600))));
        assert_eq!(Command::parse("kill", &[]).unwrap(), Some(Command::Kill));
        assert_eq!(Command::parse("unlimited", &["on"]).unwrap(), Some(Command::Unlimited(true)));
        assert!(Command::parse("unlimited", &["yes"]).is_err());
        assert_eq!(Command::parse("ammo", &["off"]).unwrap(), Some(Command::InfiniteAmmo(false)));
        assert_eq!(Command::parse("botammo", &["on"]).unwrap(), Some(Command::BotAmmo(true)));
        assert_eq!(Command::parse("bots", &["unlimited", "on"]).unwrap(), Some(Command::Bots(Box::new(Command::Unlimited(true)))));
        assert_eq!(Command::parse("bots", &["health", "30"]).unwrap(), Some(Command::Bots(Box::new(Command::Health(30)))));
        assert!(Command::parse("bots", &["godmode", "on"]).is_err(), "only commands that change the bot itself");
        assert!(Command::parse("bots", &[]).is_err());
        assert_eq!(Command::parse("score", &["3", "12"]).unwrap(), Some(Command::Score(3, 12)));
        assert!(Command::parse("score", &["-1", "0"]).is_err());
        assert_eq!(Command::parse("heal", &[]).unwrap(), Some(Command::Heal));
        assert_eq!(Command::parse("team", &["alpha"]).unwrap(), Some(Command::Team(Some(Team::Alpha))));
        assert_eq!(Command::parse("team", &["bravo"]).unwrap(), Some(Command::Team(Some(Team::Bravo))));
        assert_eq!(Command::parse("team", &["none"]).unwrap(), Some(Command::Team(None)));
        assert_eq!(Command::parse("teamsync", &[]).unwrap(), Some(Command::TeamSync));
        assert_eq!(Command::parse("sessions", &[]).unwrap(), None);
        for (verb, args) in [("health", &["-1"][..]), ("health", &[]), ("spawn", &["1", "2"]), ("spawn", &["1", "2", "nan"]),
            ("timeleft", &["0"]), ("timeleft", &["86401"]), ("timeleft", &["ingame", "60"]), ("refill", &["now"]),
            ("kill", &["now"]), ("heal", &["100"]), ("team", &[]), ("team", &["-1"]), ("team", &["12"]),
            ("team", &["alpha", "bravo"]), ("teamsync", &["alpha"])] {
            assert!(Command::parse(verb, args).is_err(), "{verb} {args:?}");
        }
    }
}
