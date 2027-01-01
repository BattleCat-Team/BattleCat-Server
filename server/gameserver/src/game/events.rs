//! Small server events shared by all worlds.

use crate::backend::Slot;
use crate::build::Build;
use crate::content::Spawn;
use crate::wire::{Id, IdTable, Reader, Writer, message};

use super::actions::FactionUpdate;
use super::world::LOCAL_PLAYER;

/// Announce IDs at the current table length before any event references their indices.
pub fn id_table(build: &Build, first_index: u32, ids: &[Id]) -> Vec<u8> {
    let mut w = Writer::default();
    w.uint(first_index);
    w.uint(u32::try_from(ids.len()).expect("ID count"));
    for &id in ids {
        w.raw_id(id);
    }
    w.into_message(build.events.id_table)
}

pub fn announce(build: &Build, table: &mut IdTable, ids: &[Id]) -> Vec<u8> {
    let first_index = table.next_index();
    let added = table.add(ids);
    if added.is_empty() { Vec::new() } else { id_table(build, first_index, &added) }
}

/// Plays `sound`, an audio event, on `agent`; nothing in builds without the event.
pub fn agent_audio(build: &Build, agent: Id, sound: Id, ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.agent_audio else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.id(sound);
    w.into_message(opcode)
}

/// What a team hears when an objective is captured. `scr_pvp_ctrl2` ("Sound event") plays the first to the attackers and
/// the second to the defenders; Domination's script leaves it out, and gets the same pair.
const CAPTURED_BY_ALLIES: Id = Id { low: 0x45DB_F118_D486_A98D, high: 0xE556_1178_786D_2692 };
const CAPTURED_BY_ENEMIES: Id = Id { low: 0x4E57_FE3C_9231_771E, high: 0xBCFC_2D9E_0710_42AC };

/// The capture sound for the receiving player.
pub fn capture_sound(build: &Build, by_allies: bool, ids: &mut IdTable) -> Vec<u8> {
    if build.events.agent_audio.is_none() { return Vec::new(); }
    let sound = if by_allies { CAPTURED_BY_ALLIES } else { CAPTURED_BY_ENEMIES };
    let mut frames = announce(build, ids, &[Id::NULL, LOCAL_PLAYER, sound]);
    frames.extend(agent_audio(build, LOCAL_PLAYER, sound, ids));
    frames
}

/// Adds an enemy to the receiver's audible enemies, which its minimap draws, or removes them. The client keeps an
/// enemy listed until it is told otherwise, and reads a listed agent unchecked: remove one before its entity.
pub fn enemy_audible(build: &Build, enemy: Id, audible: bool, ids: &IdTable) -> Vec<u8> {
    const AUDIBLE: i32 = 1; // 2 is a ping, which also names its source.
    let Some(event) = build.events.agent_perceived else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(enemy);
    w.id(Id::NULL);
    w.int(AUDIBLE);
    w.boolean(audible);
    w.into_message(event)
}

pub fn remove_entity(build: &Build, entity: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.uint(1); // UID list.
    w.id(entity);
    w.into_message(build.events.remove_entity)
}

/// The local player's owned store items: store UID and quantity pairs the client keeps
/// (with the store ownership switches, an item is usable only with a positive quantity),
/// then the store UIDs it removes.
pub fn owned_store_items(build: &Build, items: &[(Id, i32)], ids: &mut IdTable) -> Vec<u8> {
    let mut frames = announce(build, ids, &items.iter().map(|&(item, _)| item).collect::<Vec<_>>());
    let mut w = Writer::with_ids(ids);
    w.uint(u32::try_from(items.len()).expect("owned store item count"));
    for &(item, quantity) in items {
        w.id(item);
        w.int(quantity);
    }
    w.uint(0);
    frames.extend(w.into_message(build.events.owned_store_items));
    frames
}

/// Active XP boosters. The native status starts the client presentation timer in a match and pauses it in the lobby.
pub fn booster_status(build: &Build, remaining: [u64; 2]) -> Vec<u8> {
    let Some(opcode) = build.events.booster_status else { return Vec::new(); };
    let mut w = Writer::default();
    w.boolean(false);
    w.uint(remaining.iter().filter(|&&ms| ms > 0).count() as u32);
    for (index, ms) in remaining.into_iter().enumerate().filter(|&(_, ms)| ms > 0) {
        w.int(index as i32 + 2);
        w.float(1.);
        w.float(ms as f32 * 0.001);
    }
    w.uint(0);
    w.into_message(opcode)
}

pub fn booster_consumed(build: &Build, ids: &mut IdTable, store: Id, stock: u32) -> Vec<u8> {
    let Some(opcode) = build.events.booster_consumed else { return Vec::new(); };
    let mut frames = announce(build, ids, &[store]);
    let mut w = Writer::with_ids(ids);
    w.int(0);
    w.uint(1);
    w.id(store);
    w.uint(stock);
    w.boolean(false);
    frames.extend(w.into_message(opcode));
    if stock == 0 {
        let mut removed = Writer::with_ids(ids);
        removed.uint(0);
        removed.uint(1);
        removed.id(store);
        frames.extend(removed.into_message(build.events.owned_store_items));
    }
    frames
}

/// A cosmetic request: the local agent and the item UID, both raw. None for other events.
pub fn equip_request(build: &Build, message: &crate::wire::Message) -> Option<anyhow::Result<(Slot, Id)>> {
    let badge = message.opcode == build.events.equip_badge;
    let mut r = Reader::new(&message.body);
    let slot = if badge { Slot::BADGES[0] } else { Slot::ALL.into_iter().find(|&slot| build.events.equip(slot) == message.opcode)? };
    Some((|| {
        let slot = if badge {
            let index = usize::try_from(r.int()?)?;
            *Slot::BADGES.get(index).ok_or_else(|| anyhow::anyhow!("invalid badge slot"))?
        } else { slot };
        let agent = r.raw_id()?;
        let item = r.raw_id()?;
        r.finish()?;
        anyhow::ensure!(agent == LOCAL_PLAYER, "a cosmetic request names agent {}", agent.to_guid());
        Ok((slot, item))
    })())
}

/// Confirms an equipped cosmetic with the request's own event; the client then applies it to
/// the agent's cosmetics (S2 506 handler 2ad4d60).
pub fn equipped(build: &Build, slot: Slot, item: Id, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = announce(build, ids, &[LOCAL_PLAYER, item]);
    let mut w = Writer::with_ids(ids);
    if let Slot::Badge(index) = slot { w.int(i32::from(index)); }
    w.id(LOCAL_PLAYER);
    w.id(item);
    frames.extend(w.into_message(build.events.equip(slot)));
    frames
}

/// Applies a character's preferred outfit (FactionUpdate kind 9, the kind the menu requests it with).
pub fn preferred_outfit(build: &Build, character: Id, outfit: Id, faction: i32, sequence: u32, ids: &mut IdTable) -> Vec<u8> {
    let mut frames = announce(build, ids, &[LOCAL_PLAYER, character, outfit]);
    let update = FactionUpdate { character, outfit, ..FactionUpdate::new(FactionUpdate::PREFERRED_OUTFIT, faction) };
    frames.extend(update.message(build, LOCAL_PLAYER, sequence, ids));
    frames
}

/// Lets BC_InGameStage finish its world step.
pub fn enter_world(build: &Build) -> Vec<u8> {
    message(build.events.enter_world, &[])
}

/// Sends the player to another server without ending their matchmaking. The client closes this connection and
/// then waits for its next assignment. None in builds without the event.
pub fn change_server(build: &Build, ids: &IdTable) -> Option<Vec<u8>> {
    const KEEP_MATCHMAKING: i32 = 4;
    let mut w = Writer::with_ids(ids);
    w.id(LOCAL_PLAYER);
    // The assignment names the real destination; the client only refuses an empty name.
    w.string("next");
    w.int(KEEP_MATCHMAKING);
    Some(w.into_message(build.events.change_server?))
}

#[derive(Debug, Clone, Copy)]
pub enum SpawnReason {
    /// Completes placement during pre-match without waiting for InGame (11).
    Placement = 1,
    /// Completes the native PvP initial-spawn state once the match is running.
    PvP = 3,
}

pub fn spawn_transition(build: &Build, agent: Id, spawn: crate::content::Spawn, reason: SpawnReason, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.int(2); // Explicit position.
    w.byte(reason as u8);
    w.i64(0);
    w.i64(0);
    w.int(0);
    for coordinate in spawn.position { w.float(coordinate); }
    w.float(spawn.angle);
    w.into_message(build.events.spawn_transition)
}

/// Pre-streams `position` into native streaming focus slot 0 (S3 452, `sub_7FF72C840600`).
/// Sending this during pre-match lets cell-mesh streaming finish during the countdown so the
/// subsequent `SpawnReason::PvP` transition at `InGame` sees slot 0 already active (`sub_7FF72C83A8B0`)
/// and completes without re-clearing the movement/streaming gate.
/// The client drops one whose timestamp is below its own spawn timestamp, which its first spawn raises above 0.
pub fn prestream_spawn(build: &Build, timestamp: u32, position: [f32; 3]) -> Vec<u8> {
    let Some(opcode) = build.events.prestream_spawn else { return Vec::new() };
    let mut w = Writer::default();
    w.uint(timestamp);
    for coordinate in position { w.float(coordinate); }
    w.into_message(opcode)
}

/// Ends the client's loading mode after the PvP spawn (S3 300). That transition turns loading on (`sub_7FF72C8FB1C0`)
/// but, with focus slot 0 prestreamed, does not restart the wait that turns it off; while it is on, the mesh streamer
/// loads nothing and the map keeps its lowest LODs until the next respawn. Naming the player's own agent only restarts
/// the wait, which ends on the next frame once InitialSpawnState is 2; before that it would freeze the player.
pub fn finish_spawn_loading(build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.release_control else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.into_message(opcode)
}

/// Marks the client's own player as joining a running match, for one whose WorldInfo could not say so yet.
pub fn join_pending(build: &Build, ids: &IdTable) -> Vec<u8> { join_in_progress(build, 0, true, LOCAL_PLAYER, ids) }

/// `agent` joined the running match and spawned: the match feed names them.
pub fn joined_in_progress(build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> { join_in_progress(build, 2, false, agent, ids) }

fn join_in_progress(build: &Build, step: i32, pending: bool, agent: Id, ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.join_in_progress else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(step);
    w.boolean(pending);
    w.id(agent);
    w.into_message(opcode)
}

/// The client's step 1: its player confirmed a kit and may spawn. It names no agent.
pub fn ready_to_join(body: &[u8]) -> anyhow::Result<()> {
    let mut r = Reader::new(body);
    let step = r.int()?;
    r.boolean()?;
    r.raw_id()?;
    r.finish()?;
    anyhow::ensure!(step == 1, "a client sent step {step} of joining in progress");
    Ok(())
}

/// The owner finished a native teleport, independently of the PvP initial-spawn state.
pub fn teleport_finished(body: &[u8]) -> anyhow::Result<()> {
    let mut r = Reader::new(body);
    let agent = r.raw_id()?;
    r.finish()?;
    anyhow::ensure!(agent == LOCAL_PLAYER, "a teleport completion names another agent");
    Ok(())
}

/// The owner's native spawn state: not spawned (0), requested (1), completed (2).
pub fn spawn_completed(body: &[u8]) -> anyhow::Result<bool> {
    let mut r = Reader::new(body);
    let agent = r.raw_id()?;
    let state = r.int()?;
    r.finish()?;
    anyhow::ensure!(agent == LOCAL_PLAYER, "a spawn state names another agent");
    anyhow::ensure!((0..=2).contains(&state), "invalid spawn state {state}");
    Ok(state == 2)
}

/// Rebuilds the selected character and rebinds the items already equipped in its inventory.
pub fn appearance_snapshot(build: &Build, agent: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2);
    w.u64(0x4000);
    w.empty();
    w.into_message(build.events.health_snapshot)
}

/// Agent snapshot with only the health fields (mask 0x10): health and secondary resource.
pub fn health_snapshot(build: &Build, agent: Id, clock: i64, health: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2); // Snapshot flag.
    w.u64(0x10); // Field mask.
    w.i64(clock);
    w.int(health);
    w.int(0);
    w.into_message(build.events.health_snapshot)
}

/// NPC resources must receive HealthFinal before applying health above their initial maximum.
pub fn npc_health_snapshot(build: &Build, agent: Id, clock: i64, health: i32, npc: &crate::content::DeployedNpc, ids: &IdTable) -> Vec<u8> {
    health_bonus_snapshot(build, agent, clock, health, npc.health_attribute, f32::from(npc.max_health) - f32::from(npc.base_health), ids)
}

/// Health together with its maximum's modifier, as a resource needs to hold more than that maximum.
pub fn health_bonus_snapshot(build: &Build, agent: Id, clock: i64, health: i32, attribute: Id, bonus: f32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(3); // Agent snapshot and attribute component.
    w.u64(0x10);
    w.i64(clock);
    w.int(health);
    w.int(0);
    w.empties(2);
    // HealthFinal ignores the enum-indexed override array. Its UID modifier is additive.
    w.uint(1);
    w.id(attribute);
    w.float(bonus);
    w.into_message(build.events.health_snapshot)
}

/// Agent snapshot mask 0x200 assigns the faction used by the native target HUD.
pub fn faction_snapshot(build: &Build, agent: Id, faction: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2);
    w.u64(0x200);
    w.id(faction);
    w.into_message(build.events.health_snapshot)
}

/// Stamina-only agent snapshot (mask 0x20), verified with the Season 2 native codec.
/// Unlike health, this mask carries no snapshot clock. The client clamps to its native maximum.
pub fn stamina_snapshot(build: &Build, agent: Id, stamina: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2);
    w.u64(0x20);
    w.int(stamina);
    w.into_message(build.events.health_snapshot)
}

/// The death screen countdowns of the local agent (S3 480, handler `17ffb90` → `fa7a70`): the
/// client deducts the time since the stamp, read on its game clock (S3 334, `180a350`), from both
/// delays. Setting the clock to the stamp in the same batch leaves the delays whole.
pub fn respawn_timer(build: &Build, now_ms: u64, rules: &crate::build::MatchRules, ids: &IdTable) -> Vec<u8> {
    let (Some(clock), Some(timer)) = (build.events.game_clock, build.events.respawn_timer) else { return Vec::new() };
    let seconds = (now_ms / 1000) as u32;
    let mut w = Writer::with_ids(ids);
    w.uint(seconds);
    let mut frames = w.into_message(clock);
    let mut w = Writer::with_ids(ids);
    w.id(LOCAL_PLAYER);
    w.uint(seconds);
    w.uint(rules.respawn_delay_ms as u32);
    w.uint(rules.forced_respawn_delay_ms as u32);
    frames.extend(w.into_message(timer));
    frames
}

/// Current Ultra charge (mask 0x4000000000), on the resource component's native scale.
pub fn ultimate_snapshot(build: &Build, agent: Id, charge: i32, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(2);
    w.u64(0x4000000000);
    w.int(charge);
    w.into_message(build.events.health_snapshot)
}

/// The client's ability usage modifier: flag 1 ties the ability to the first charge, which only 1000 makes usable, and
/// flag 2 the ultra to the second.
pub fn ability_usage(build: &Build, agent: Id, withheld: bool, ids: &IdTable) -> Vec<u8> {
    let Some(opcode) = build.events.ability_usage else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(agent);
    w.byte(u8::from(withheld));
    w.int(if withheld { 0 } else { 1000 });
    w.int(0);
    w.into_message(opcode)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MetaValue { Bool(bool), Int(i32), Float(f32), Id(Id) }

/// RShared_MetaDataSyncNetworkEvent: values of an entity's replicated metadata, by network ID.
/// Tags as in the native variant serializer (`d618e50`). A variable the entity cannot resolve ends the client's connection (DELTA-08).
pub fn metadata_sync(build: &Build, entity: Id, values: &[(i32, MetaValue)], ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.metadata_sync else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.uint(values.len() as u32);
    for &(id, value) in values {
        w.int(id);
        match value {
            MetaValue::Bool(value) => { w.uint(0); w.boolean(value); }
            MetaValue::Int(value) => { w.uint(1); w.int(value); }
            MetaValue::Float(value) => { w.uint(2); w.float(value); }
            MetaValue::Id(value) => { w.uint(6); w.id(value); }
        }
    }
    w.boolean(false);
    w.into_message(event)
}

/// A server's answer to a graph's `WaitForSource` node with source Server, without values (graphOutputs: the
/// actor count, actor, graph instance, node, a false flag and the value list). `season2-wait-for-source-raw.hex`
/// passes S2's native decoder and validator.
pub fn wait_for_source(build: &Build, actor: Id, instance: Id, node: i32, ids: &IdTable) -> Vec<u8> {
    source_result(build, actor, instance, node, None, ids)
}

pub fn source_result(build: &Build, actor: Id, instance: Id, node: i32, value: Option<bool>, ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.graph_outputs else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(node);
    w.boolean(false);
    w.uint(u32::from(value.is_some()));
    if let Some(value) = value {
        w.string("bool");
        w.string(if value { "true" } else { "false" });
    }
    w.into_message(event)
}

/// Server answer to a `WaitForSource` node carrying one `integer` (Shock Punch's `AnimationVariant`).
pub fn wait_for_source_int(build: &Build, actor: Id, instance: Id, node: i32, value: i32, ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.graph_outputs else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(node);
    w.boolean(false);
    w.uint(1);
    w.string("integer");
    w.string(&value.to_string());
    w.into_message(event)
}

/// Server answer to a `WaitForSource` node listing agents, as the recipient names them. The EMP impact graph counts
/// the hostile ones, which gives the thrower's crosshair the EMP hit marker.
pub fn wait_for_source_agents(build: &Build, actor: Id, instance: Id, node: i32, agents: &[Id], ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.graph_outputs else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(node);
    w.boolean(false);
    w.uint(1);
    w.string("RShared:Agent");
    let list: Vec<String> = agents.iter().map(|agent| format!("#&{}", agent.to_guid())).collect();
    w.string(&format!("{{ {} }}", list.join(", ")));
    w.into_message(event)
}

/// Server answer to a `WaitForSource` node carrying one `float3` position (Shock Wire ground raycast).
pub fn wait_for_source_vec3(build: &Build, actor: Id, instance: Id, node: i32, value: [f32; 3], ids: &IdTable) -> Vec<u8> {
    wait_for_source_vec3s(build, actor, instance, node, &[value], ids)
}

/// The same with several positions or directions, such as a camera and its view.
pub fn wait_for_source_vec3s(build: &Build, actor: Id, instance: Id, node: i32, values: &[[f32; 3]], ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.graph_outputs else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(node);
    w.boolean(false);
    w.uint(values.len() as u32);
    for value in values {
        w.string("float3");
        w.string(&format!("{} {} {}", value[0], value[1], value[2]));
    }
    w.into_message(event)
}

/// `BCShared_SkillScriptSkillAndGadgetCatcherVolumeModifierNetworkEvent` (S3 389, S2 387): triggers ADS
/// interception zap VFX from `instance` on `actor` toward `position`.
#[allow(clippy::too_many_arguments)]
pub fn catcher_volume(build: &Build, actor: Id, instance: Id, node: i32, target_owner: Id, position: [f32; 3], throw_id: u8, projectile: bool, ids: &IdTable) -> Vec<u8> {
    let event = build.events.catcher;
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(node);
    w.boolean(false);
    w.id(target_owner);
    for coordinate in position { w.float(coordinate); }
    w.byte(throw_id);
    w.boolean(projectile);
    w.into_message(event)
}

/// What a talent-rule record does to its rule instance on the client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TalentRuleState {
    /// Creates the rule instance and activates one of its actions for this time.
    Activate { remaining_ms: u64 },
    /// Renews an active action and its rule instance's expiration.
    Refresh { remaining_ms: u64 },
    End,
}

/// RShared_TalentRuleEvent with one record for `agent`. Client health stays server-owned.
pub fn talent_rule(build: &Build, agent: Id, instance: Id, action: Id, state: TalentRuleState, ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.talent_rule else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.uint(1);
    for id in [agent, instance, action, Id::NULL, Id::NULL, agent] { w.id(id); }
    w.boolean(false);
    if build.layout.talent_rule_int { w.int(0); }
    match state {
        TalentRuleState::Activate { remaining_ms } | TalentRuleState::Refresh { remaining_ms } => {
            w.int(if matches!(state, TalentRuleState::Refresh { .. }) { 2 } else { 1 });
            w.uint(1);
            w.id(agent);
            w.i64(remaining_ms as i64);
        }
        TalentRuleState::End => {
            w.int(6);
            w.uint(0);
        }
    }
    w.into_message(event)
}

/// RShared_ExitAfterlifeNetworkEvent: a respawn request (client) or spawn (server).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExitAfterlife {
    pub agent: Id,
    pub position: [f32; 3],
    pub angle: f32,
    pub health: i32,
    pub kind: i32,
    pub other: Id,
    pub first: u64,
    pub second: u64,
}

impl ExitAfterlife {
    /// Kind 0 performs the positional spawn; kind 1 does not relocate the local player.
    /// Health is restored separately through a snapshot before this event.
    pub fn spawn(agent: Id, spawn: Spawn) -> Self {
        Self { agent, position: spawn.position, angle: spawn.angle, health: 0, kind: 0, other: Id::NULL, first: 0, second: 0 }
    }

    pub fn request(body: &[u8], player: Id) -> anyhow::Result<Self> {
        let request = Self::parse(body)?;
        anyhow::ensure!(request.agent == player, "respawn targets a different player");
        anyhow::ensure!(request.kind == 0, "a client can only request a respawn");
        Ok(request)
    }

    /// Client requests carry raw IDs.
    pub fn parse(body: &[u8]) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let agent = r.raw_id()?;
        let position = r.finite_vec3()?;
        let angle = r.f32()?;
        anyhow::ensure!(angle.is_finite(), "non-finite respawn heading");
        let event = Self {
            agent,
            position,
            angle,
            health: r.int()?,
            kind: r.int()?,
            other: r.raw_id()?,
            first: r.u64()?,
            second: r.u64()?,
        };
        r.finish()?;
        Ok(event)
    }

    pub fn message(&self, build: &Build, ids: &IdTable) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.id(self.agent);
        for coordinate in self.position {
            w.float(coordinate);
        }
        w.float(self.angle);
        w.int(self.health);
        w.int(self.kind);
        w.id(self.other);
        w.u64(self.first);
        w.u64(self.second);
        w.into_message(build.events.exit_afterlife)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{all, season2, season3};
    use crate::wire::Message;

    fn table() -> IdTable {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 42, high: 0 }, LOCAL_PLAYER]);
        ids
    }

    #[test]
    fn capture_sounds_differ_by_side() {
        assert_eq!(CAPTURED_BY_ALLIES.to_guid(), "45DBF118D486A98DE5561178786D2692");
        assert_eq!(CAPTURED_BY_ENEMIES.to_guid(), "4E57FE3C9231771EBCFC2D9E071042AC");
        for build in crate::build::all() {
            for (by_allies, sound) in [(true, CAPTURED_BY_ALLIES), (false, CAPTURED_BY_ENEMIES)] {
                let mut ids = IdTable::default();
                let frames = capture_sound(build, by_allies, &mut ids);
                assert!(frames.ends_with(&agent_audio(build, LOCAL_PLAYER, sound, &ids)));
            }
        }
    }

    #[test]
    fn changing_server_keeps_the_search_and_exists_in_season_3_only() {
        let (s2, s3) = (crate::build::season2(), crate::build::season3());
        let mut ids = IdTable::default();
        ids.add(&[LOCAL_PLAYER]);
        assert!(change_server(s2, &ids).is_none());
        let message = crate::wire::Message::parse(&change_server(s3, &ids).unwrap()).unwrap();
        assert_eq!(message.opcode, 442);
        let mut r = crate::wire::Reader::new(&message.body);
        assert_eq!((r.uint().unwrap(), r.string(255).unwrap(), r.int().unwrap()), (ids.index(LOCAL_PLAYER).unwrap(), "next", 4));
        r.finish().unwrap();
    }

    #[test]
    fn the_respawn_timer_stamps_its_delays_with_the_game_clock_it_sets() {
        let rules = crate::build::MatchRules { state_durations_ms: [0; 22], score_limit: 100, kill_score: 1,
            respawn_delay_ms: 1800, forced_respawn_delay_ms: 9800, attack_defend: false, capture_points: false, rounds: 1, rounds_to_win: 1, elimination_draws: None, later_selection_ms: None, swap_after: None, round_rules: Vec::new(), unique_abilities: false, capture_bonus_ms: 0, escort: None, occupy: None, hot_shot: None, bomb: None, ultimate_charge: None,
            overtime_depletion_ms: 0, overtime_max_active_ms: 0, between_rounds_ms: 0, trophy: None };
        // S2 331/478 and S3 334/480 have the same layouts (`1a79360`/`1a567a0`, `217d0c0`/`2177f80`).
        for (build, clock_event, timer_event) in [(season2(), 331, 478), (season3(), 334, 480)] {
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&respawn_timer(build, 61_500, &rules, &table()));
            let messages: Vec<_> = std::iter::from_fn(|| reader.next_frame().unwrap()).map(|frame| Message::parse(&frame).unwrap()).collect();
            let mut clock = Writer::default();
            clock.uint(61);
            let ids = table();
            let mut timer = Writer::with_ids(&ids);
            timer.id(LOCAL_PLAYER);
            for value in [61, 1800, 9800] { timer.uint(value); }
            assert_eq!(messages, [Message::parse(&clock.into_message(clock_event)).unwrap(), Message::parse(&timer.into_message(timer_event)).unwrap()]);
        }
    }

    #[test]
    fn target_faction_snapshot_matches_both_original_codecs_and_validators() {
        let target = Id { low: 0x10000, high: 0x100000000 };
        let faction = Id::from_guid("6B33C8FE5B865BE800088955B66C77A8").unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, target, faction]);
        for (build, expected) in [(season2(), fixture!("season2-target-faction-snapshot")),
                                  (season3(), fixture!("season3-target-faction-snapshot"))] {
            let event = Message::parse(&faction_snapshot(build, target, faction, &ids)).unwrap();
            assert_eq!(event.body, expected);
        }
    }

    #[test]
    fn empty_id_table_is_a_complete_frame() {
        for build in all() {
            let event = Message::parse(&id_table(build, 0, &[])).unwrap();
            assert_eq!((event.opcode, event.body), (build.events.id_table, vec![0, 0]));
        }
    }

    #[test]
    fn owned_store_items_are_announced_index_and_quantity_pairs() {
        // Live in Season 3: three player cards sent this way became usable in the menu.
        let cards = [Id::from_guid("EC7D1F47612FE3410002CDD8A76C1205").unwrap(), Id::from_guid("E467B5646271939C0002BCDA44C4275D").unwrap()];
        for build in all() {
            let mut ids = table();
            let mut reader = crate::wire::FrameReader::default();
            reader.push(&owned_store_items(build, &[(cards[0], 1), (cards[1], 5000)], &mut ids));
            let announcement = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
            assert_eq!((announcement.opcode, &announcement.body[..2]), (build.events.id_table, &[3, 2][..]));
            let event = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
            // Two entries (indices 3 and 4, quantities 1 and 5000 as ZigZag), then no removals.
            assert_eq!((event.opcode, event.body), (build.events.owned_store_items, vec![2, 3, 2, 4, 0x90, 0x4e, 0]));
            assert!(reader.next_frame().unwrap().is_none());
        }
    }

    #[test]
    fn cosmetic_requests_are_confirmed_with_the_same_event() {
        // Captured in Season 3: the player card request for Reboot.
        let request = Message::parse(&fixture!("season3-equip-player-card")).unwrap();
        let reboot = Id::from_guid("D6785269612E868B0002CDDF42B517B7").unwrap();
        assert_eq!(equip_request(season3(), &request).unwrap().unwrap(), (Slot::PlayerCard, reboot));
        assert!(equip_request(season3(), &Message::parse(&empty_id_table()).unwrap()).is_none());
        let mut forged = Writer::default();
        forged.raw_id(Id { low: 42, high: 0 });
        forged.raw_id(reboot);
        let forged = Message::parse(&forged.into_message(season3().events.equip_player_card)).unwrap();
        assert!(equip_request(season3(), &forged).unwrap().is_err(), "only the local agent's cosmetics");

        let mut ids = table();
        let mut reader = crate::wire::FrameReader::default();
        reader.push(&equipped(season3(), Slot::PlayerCard, reboot, &mut ids));
        let announcement = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!((announcement.opcode, &announcement.body[..2]), (season3().events.id_table, &[3, 1][..]));
        // Live in Season 3: the local agent's and the card's table indices equipped the card.
        let event = Message::parse(&reader.next_frame().unwrap().unwrap()).unwrap();
        assert_eq!((event.opcode, event.body), (511, vec![2, 3]));
    }

    fn empty_id_table() -> Vec<u8> {
        id_table(season3(), 0, &[])
    }

    #[test]
    fn metadata_values_carry_a_type_tag_and_the_trailing_flag_shares_the_bool_byte() {
        let ids = table();
        let agent = ids.index(LOCAL_PLAYER).unwrap() as u8;
        let values = [(25, MetaValue::Bool(true)), (65, MetaValue::Int(1))];
        let event = Message::parse(&metadata_sync(season3(), LOCAL_PLAYER, &values, &ids)).unwrap();
        assert_eq!(event.opcode, 25);
        assert_eq!(event.body, [agent, 2, 50, 0, 1, 0x82, 1, 1, 2]);
        let season2 = Message::parse(&metadata_sync(season2(), LOCAL_PLAYER, &values, &ids)).unwrap();
        assert_eq!((season2.opcode, season2.body), (22, event.body), "S2 22 shares S3 25's layout");
        let float = Message::parse(&metadata_sync(season3(), LOCAL_PLAYER, &[(78, MetaValue::Float(0.25))], &ids)).unwrap();
        assert_eq!(float.body, [agent, 1, 156, 1, 2, 0, 0, 128, 62, 0]);
        // Tag 6 is the ID writer in both variant serializers (S3 `25c8e50`, S2 `1a6fe00`).
        let id = Message::parse(&metadata_sync(crate::build::season2(), LOCAL_PLAYER, &[(1, MetaValue::Id(LOCAL_PLAYER))], &ids)).unwrap();
        assert_eq!(id.body, [agent, 1, 2, 6, agent, 0]);
    }

    #[test]
    fn a_talent_rule_record_activates_and_refreshes_an_action_and_ends_without_targets() {
        let (instance, rule) = (Id { low: 7, high: 9 }, Id { low: 8, high: 9 });
        let mut ids = table();
        ids.add(&[instance, rule]);
        let build = season3();
        let index = |id| ids.index(id).unwrap() as u8;
        let agent = index(LOCAL_PLAYER);
        let header = [1, agent, index(instance), index(rule), 0, 0, agent, 0, 0];
        let event = Message::parse(&talent_rule(build, LOCAL_PLAYER, instance, rule, TalentRuleState::Activate { remaining_ms: 6000 }, &ids)).unwrap();
        assert_eq!(event.opcode, 45);
        assert_eq!(event.body[..9], header);
        assert_eq!(event.body[9..], [2, 1, agent, 0xE0, 0x5D], "the time is a ZigZag long in milliseconds");
        let refresh = Message::parse(&talent_rule(build, LOCAL_PLAYER, instance, rule,
            TalentRuleState::Refresh { remaining_ms: 200 }, &ids)).unwrap();
        assert_eq!(refresh.body[..9], header);
        assert_eq!(refresh.body[9..], [4, 1, agent, 0x90, 3]);
        let event = Message::parse(&talent_rule(build, LOCAL_PLAYER, instance, rule, TalentRuleState::End, &ids)).unwrap();
        assert_eq!(event.body[9..], [12, 0]);
        // S2 42 (record serializer `1ce1810`) lacks the int S3 45 (`281f500`) reads after the bool.
        let older = Message::parse(&talent_rule(season2(), LOCAL_PLAYER, instance, rule, TalentRuleState::End, &ids)).unwrap();
        assert_eq!((older.opcode, &older.body[..8], &older.body[8..]), (42, &header[..8], &[12, 0][..]));
    }

    #[test]
    fn a_wait_for_source_answer_matches_the_native_decoder() {
        let instance = Id { low: 7, high: 9 };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, Id { low: 0x10, high: 0x20 }, LOCAL_PLAYER, instance]);
        let event = Message::parse(&wait_for_source(season2(), LOCAL_PLAYER, instance, 2231, &ids)).unwrap();
        assert_eq!(event.opcode, season2().events.graph_outputs.unwrap());
        assert_eq!(event.body, fixture!("season2-wait-for-source-raw"));
    }

    #[test]
    fn announcements_append_at_the_current_table_length() {
        let mut ids = table();
        let fresh = Id { low: 7, high: 9 };
        let event = Message::parse(&announce(season2(), &mut ids, &[LOCAL_PLAYER, fresh])).unwrap();
        // Index 3 follows the three known IDs; only the new ID is sent.
        assert_eq!(event.body[..2], [3, 1]);
        assert_eq!(ids.index(fresh), Some(3));
        assert!(announce(season2(), &mut ids, &[fresh]).is_empty());
    }

    #[test]
    fn health_snapshots_match_the_native_encoders_and_decoders() {
        // S2: 1a66980/177b3e0; S3: 1a72690/232b820 and 232b330/226e320 in an isolated dump emulator.
        for (build, delimiter, fixture) in [(season2(), 14, fixture!("season2-initial-health")),
                                            (season3(), 17, fixture!("season3-initial-health"))] {
            let event = Message::parse(&health_snapshot(build, LOCAL_PLAYER, 52105, 100, &table())).unwrap();
            assert_eq!(event.opcode, delimiter);
            assert_eq!(event.body, fixture);
        }
    }

    #[test]
    fn npc_health_initialization_matches_both_native_codecs_and_validators() {
        let entity = Id { low: 0x200, ..LOCAL_PLAYER };
        let npc = crate::content::items::deployed_npc();
        let mut ids = IdTable::default(); ids.add(&[Id::NULL, LOCAL_PLAYER, entity, npc.health_attribute]);
        for build in [season2(), season3()] {
            let event = Message::parse(&npc_health_snapshot(build, entity, 52105, 400, &npc, &ids)).unwrap();
            assert_eq!(event.opcode, build.events.health_snapshot);
            assert_eq!(event.body, fixture!("barrier-health-initial-raw"));
        }
    }

    #[test]
    fn stamina_snapshot_matches_the_season2_native_encoder_and_decoder() {
        // 1a66980 -> 177b3e0 -> 177aef0 -> 16b13b0; current stamina at snapshot+540.
        // Applied by 24871b0 through resource virtual+56 (1b37c10).
        let event = Message::parse(&stamina_snapshot(season2(), LOCAL_PLAYER, 200, &table())).unwrap();
        assert_eq!(event.opcode, 14);
        assert_eq!(event.body, fixture!("season2-initial-stamina"));
    }

    #[test]
    fn ultimate_charge_snapshot_matches_both_original_codecs() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        for build in [season2(), season3()] {
            let event = Message::parse(&ultimate_snapshot(build, LOCAL_PLAYER, 1000, &ids)).unwrap();
            assert_eq!(event.opcode, build.events.health_snapshot);
            assert_eq!(event.body, fixture!("season2-ultimate-charge"));
        }
    }

    #[test]
    fn exit_afterlife_round_trips_the_captured_respawn() {
        let raw = [0x48, 0x9b, 0x01, 0x80, 0x80, 0x80, 0x80, 0x10, 0x01, 0, 0, 0, 0, 0x03, 0x9a, 0x15,
            0xc0, 0, 0, 0, 0, 0, 0, 0, 0, 0xc8, 0x01, 0, 0, 0, 0x80, 0x87, 0xa7, 0x0e, 0x88, 0xfd, 0x07];
        let message = Message::parse(&raw).unwrap();
        assert_eq!(message.opcode, season3().events.exit_afterlife);
        let event = ExitAfterlife::parse(&message.body).unwrap();
        assert_eq!(event.agent, LOCAL_PLAYER);
        assert_eq!((event.health, event.kind, event.other), (100, 0, Id::NULL));
        assert_eq!((event.first, event.second), (30_000_000, 130_696));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let reply = Message::parse(&event.message(season3(), &ids)).unwrap();
        assert_eq!(reply.opcode, season3().events.exit_afterlife);
        assert_eq!(reply.body[0], 1);
        assert_eq!(&reply.body[1..20], &message.body[6..25]);
        assert_eq!(reply.body[20], 0);
        assert_eq!(&reply.body[21..], &message.body[27..]);
    }

    #[test]
    fn exit_afterlife_uses_native_signed_fields() {
        let mut raw = Writer::default();
        raw.id(LOCAL_PLAYER);
        for _ in 0..4 {
            raw.float(0.0);
        }
        raw.int(-1);
        raw.int(2);
        raw.id(Id::NULL);
        raw.u64(0);
        raw.u64(0);
        let event = ExitAfterlife::parse(&raw.into_bytes()).unwrap();
        assert_eq!((event.health, event.kind), (-1, 2));
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        for build in all() {
            let message = Message::parse(&event.message(build, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.exit_afterlife);
            // Native int@104 and int@96: -1 -> 1, permission kind 2 -> 4.
            assert_eq!(&message.body[17..19], &[1, 4]);
        }
    }

    #[test]
    fn practice_positional_spawn_matches_both_original_codecs() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        let spawn = crate::content::get().practice_zone.spawn;
        let raw = fixture!("practice-spawn-raw");
        let event = ExitAfterlife::parse(&raw).unwrap();
        assert_eq!(event, ExitAfterlife::spawn(LOCAL_PLAYER, spawn));
        for build in all() {
            let message = Message::parse(&event.message(build, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.exit_afterlife);
            assert_eq!(message.body[0], 1);
            // The player's raw UID is six bytes; the null UID is two. Each becomes one index.
            assert_eq!(&message.body[1..message.body.len() - 3], &raw[6..raw.len() - 4]);
            assert_eq!(&message.body[message.body.len() - 3..], &[0, 0, 0]);
        }
    }

    #[test]
    fn an_initial_arena_spawn_matches_both_original_codecs_and_validators() {
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        for (build, reason, expected) in [
            (season2(), SpawnReason::Placement, fixture!("season2-arena-preparation-transition")),
            (season3(), SpawnReason::Placement, fixture!("season3-arena-preparation-transition")),
            (season2(), SpawnReason::PvP, fixture!("season2-arena-spawn-transition")),
            (season3(), SpawnReason::PvP, fixture!("season3-arena-spawn-transition"))] {
            let plan = super::super::match_world::test_plan(build, 1, 1, 0, 2);
            let message = Message::parse(&spawn_transition(build, LOCAL_PLAYER, plan.spawn, reason, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.spawn_transition);
            assert_eq!(message.body, expected);
        }
    }

    #[test]
    fn teleport_completion_requires_the_owner_and_the_complete_native_body() {
        let body = fixture!("player-teleport-finished-raw");
        teleport_finished(&body).unwrap();
        for length in 0..body.len() { assert!(teleport_finished(&body[..length]).is_err()); }
        let mut trailing = body; trailing.push(0);
        assert!(teleport_finished(&trailing).is_err());
        let mut foreign = Writer::default(); foreign.raw_id(Id { low: 2, ..LOCAL_PLAYER });
        assert!(teleport_finished(&foreign.into_bytes()).is_err());
    }

    #[test]
    fn respawn_requests_reject_server_completions_foreign_players_and_non_finite_positions() {
        let mut complete = fixture!("practice-spawn-raw");
        complete[23] = 2; // kind 1, after the one-byte health field.
        assert!(ExitAfterlife::request(&complete, LOCAL_PLAYER).is_err());
        let mut request = complete.clone();
        request[23] = 0;
        assert!(ExitAfterlife::request(&request, LOCAL_PLAYER).is_ok());
        assert!(ExitAfterlife::request(&request, Id::NULL).is_err());
        for (offset, value) in [(6, f32::NAN), (18, f32::INFINITY)] {
            let mut bad = request.clone();
            bad[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            assert!(ExitAfterlife::request(&bad, LOCAL_PLAYER).is_err());
        }
    }
}
