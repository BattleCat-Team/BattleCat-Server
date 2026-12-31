//! Native skill-start containers.
//! Parsing a request does not authorize its script or execute its graph.

use anyhow::ensure;

use crate::build::{Build, Codec};
use crate::wire::{Id, IdTable, Reader, Writer};

pub mod ads;
mod deployment;
pub mod ballistic;
pub mod camera;
mod equipped;
pub mod fire;
mod grenade;
mod hijack;
pub mod shock_wire;
mod status;
pub mod turret;
pub use deployment::Deployment;
pub use equipped::{flash_shield, EquippedSkill, Field, FlashShield, FlashShieldConfig};
pub use grenade::{Stuck, Grenade, MineEvent};
pub use hijack::Targets;
pub use shock_wire::{ShockWireState, WireObject};
pub use status::UserStatus;

/// The instance of a graph's first native child. Native contexts seed their child counter with
/// 100 times the third dword of the instance; the child keeps the other dwords.
pub fn first_child(instance: Id) -> Id { nth_child(instance, 1) }

/// The `n`th native child (counting from 1) of an instance.
pub fn nth_child(instance: Id, n: u32) -> Id {
    let counter = (instance.high as u32).wrapping_mul(100).wrapping_add(n);
    Id { low: instance.low, high: (instance.high & 0xffff_ffff_0000_0000) | u64::from(counter) }
}

/// Starts a client graph the server owns, such as a passive talent or the Practice refill graph.
pub fn start(build: &Build, actor: Id, script: Id, instance: Id, ids: &IdTable) -> Vec<u8> {
    StartRequest { actor, scripts: [script, Id::NULL, Id::NULL], instance, arguments: Vec::new(), flags: 0,
        reused_instance: false }.message(ids, build)
}

/// Starts a graph whose `Init` takes one `float3` pin, such as Legion's detonation (`TargetPosition`).
pub fn start_at(build: &Build, actor: Id, script: Id, instance: Id, position: [f32; 3], ids: &IdTable) -> Vec<u8> {
    StartRequest { actor, scripts: [script, Id::NULL, Id::NULL], instance,
        arguments: vec![Argument { type_name: "float3".to_owned(), text: format!("{} {} {}", position[0], position[1], position[2]) }],
        flags: 0, reused_instance: false }.message(ids, build)
}

/// Starts a talent rule's graph, which reads its time left from the rule instance on the client.
pub fn start_for_rule(build: &Build, actor: Id, script: Id, instance: Id, rule_instance: Id, ids: &IdTable) -> Vec<u8> {
    StartRequest { actor, scripts: [script, Id::NULL, Id::NULL], instance,
        arguments: vec![Argument { type_name: "uid".to_owned(), text: format!("#{}", rule_instance.to_guid()) }],
        flags: 0, reused_instance: false }.message(ids, build)
}

/// Ends a running graph. False includes locally created instances in the native cleanup queue.
pub fn stop(build: &Build, actor: Id, instance: Id, ids: &IdTable) -> Vec<u8> {
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.boolean(false);
    w.into_message(build.events.skill_stop)
}

/// RShared_SkillScriptPulseCreationNetworkEvent: the reply a graph's CreatePulse node waits for.
pub fn pulse_created(build: &Build, actor: Id, instance: Id, node: i32, pulse: i32, ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.pulse_creation else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(node);
    w.boolean(false);
    w.int(pulse);
    w.into_message(event)
}

/// Confirms networked graph variables before their five-second local predictions expire.
pub fn sync_floats(build: &Build, actor: Id, instance: Id, values: &[(i32, f32)], ids: &IdTable) -> Vec<u8> {
    let values: Vec<_> = values.iter().map(|&(index, value)| (index, "float", value.to_string())).collect();
    sync_variables(build, actor, instance, &values, ids)
}

pub fn sync_vec3(build: &Build, actor: Id, instance: Id, index: i32, value: [f32; 3], ids: &IdTable) -> Vec<u8> {
    sync_variables(build, actor, instance, &[(index, "float3", format!("{} {} {}", value[0], value[1], value[2]))], ids)
}

pub fn sync_bool(build: &Build, actor: Id, instance: Id, index: i32, value: bool, ids: &IdTable) -> Vec<u8> {
    sync_variables(build, actor, instance, &[(index, "bool", value.to_string())], ids)
}

/// Variable index, native type name and JSON value of each networked graph variable.
fn sync_variables(build: &Build, actor: Id, instance: Id, values: &[(i32, &str, String)], ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.skill_variables else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(1);
    w.id(actor);
    w.id(instance);
    w.int(0);
    w.boolean(false);
    w.uint(values.len() as u32);
    for (index, type_name, value) in values {
        w.int(*index);
        w.string(type_name);
        w.string(value);
    }
    w.into_message(event)
}

/// RShared_PulseStateNetworkEvent with one entry: `Entity:PulseActive` and the HUD's reveal text
/// read it. Client 142772E00 adds an active entry and removes the one with the same IDs otherwise.
pub fn pulse_state(build: &Build, target: Id, group: Id, source: Id, active: Option<u64>, pulse_type: i32, ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.pulse_state else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.int(0);
    w.uint(1);
    w.id(target);
    w.id(group);
    w.id(source);
    w.boolean(active.is_some());
    if let Some(duration_ms) = active { w.i64(duration_ms as i64); }
    w.int(pulse_type);
    w.into_message(event)
}

/// Tells a client that `actor` no longer holds a shield.
pub fn shield_lowered(build: &Build, actor: Id, ids: &IdTable) -> Vec<u8> {
    let Some(event) = build.events.shield_state else { return Vec::new() };
    let mut w = Writer::with_ids(ids);
    w.id(actor);
    w.boolean(false);
    w.boolean(false);
    w.int(0);
    w.int(0);
    w.float(0.);
    w.boolean(false);
    w.into_message(event)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Argument {
    pub type_name: String,
    pub text: String,
}

/// The completion of one node in an owned graph; it does not authorize another script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeFinished {
    pub instance: Id,
    pub node: i32,
}

impl NodeFinished {
    pub fn parse(body: &[u8], actor: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        ensure!(r.int()? == 1, "unsupported skill-node actor count");
        ensure!(r.raw_id()? == actor, "skill node targets another player");
        let result = Self { instance: r.raw_id()?, node: r.int()? };
        // The network wrapper appends a packed flag and an unsigned value (S3 2781bc0).
        r.boolean()?;
        r.uint()?;
        r.finish()?;
        Ok(result)
    }

    /// A finished `CancelSkill` node has its own event (S3 379), which ends with the flag.
    pub fn parse_cancel(body: &[u8], actor: Id) -> anyhow::Result<Self> {
        Self::parse(&[body, &[0]].concat(), actor)
    }
}

/// An `InteractionNode` of an owned graph reports an agent's interaction (S3 352, S2 349; payload `2781a20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interaction {
    pub instance: Id,
    pub node: i32,
    pub agent: Id,
    /// The node's raw interaction state: 0 fires its interacted output (pin 101), 1 and 2 end the interaction.
    pub state: u8,
}

impl Interaction {
    pub const INTERACTED: u8 = 0;

    pub fn parse(body: &[u8], actor: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        ensure!(r.int()? == 1, "unsupported interaction actor count");
        ensure!(r.raw_id()? == actor, "interaction targets another player");
        let (instance, node) = (r.raw_id()?, r.int()?);
        r.boolean()?;
        let agent = r.raw_id()?;
        let state = r.byte()?;
        r.finish()?;
        Ok(Self { instance, node, agent, state })
    }
}

/// The values the owner's graph produced at one node (`bool`, `RShared:Entity`, `float3`, ... as text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeOutputs {
    pub instance: Id,
    pub node: i32,
    pub values: Vec<(String, String)>,
}

impl NodeOutputs {
    pub fn parse(body: &[u8], actor: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        ensure!(r.int()? == 1, "unsupported node-output actor count");
        ensure!(r.raw_id()? == actor, "node outputs target another player");
        let (instance, node) = (r.raw_id()?, r.int()?);
        r.boolean()?;
        let count = r.uint()?;
        ensure!(count <= 16, "too many node outputs");
        let values = (0..count).map(|_| Ok((r.string(64)?.to_owned(), r.string(256)?.to_owned()))).collect::<anyhow::Result<_>>()?;
        r.finish()?;
        Ok(Self { instance, node, values })
    }

    /// A reported entity array: one `RShared:Entity` value written `{ #&<32 hex digits>, ... }`, the IDs
    /// as the sender's world names them.
    pub fn entities(&self) -> Option<Vec<Id>> {
        let [(kind, text)] = self.values.as_slice() else { return None; };
        if kind != "RShared:Entity" { return None; }
        let list = text.strip_prefix('{')?.strip_suffix('}')?;
        list.split(',').map(str::trim).filter(|item| !item.is_empty())
            .map(|item| Id::from_guid(item.strip_prefix("#&")?).ok()).collect()
    }

    /// Exactly `N` finite `float3` values.
    pub fn vectors<const N: usize>(&self) -> Option<[[f32; 3]; N]> {
        if self.values.len() != N { return None; }
        let mut vectors = [[0.; 3]; N];
        for (vector, (kind, text)) in vectors.iter_mut().zip(&self.values) {
            if kind != "float3" { return None; }
            let mut axes = text.split(' ').map(str::parse::<f32>);
            *vector = [axes.next()?.ok()?, axes.next()?.ok()?, axes.next()?.ok()?];
            if axes.next().is_some() || !vector.iter().all(|v| v.is_finite()) { return None; }
        }
        Some(vectors)
    }

    /// Where a ray cast hit, if this reports one: `bool true`, the entity, `float3`.
    pub fn hit(&self) -> Option<[f32; 3]> {
        let [(kind, hit), _, (position_kind, position)] = self.values.as_slice() else { return None; };
        if kind != "bool" || hit != "true" || position_kind != "float3" { return None; }
        let mut axes = position.split(' ').map(str::parse::<f32>);
        let point = [axes.next()?.ok()?, axes.next()?.ok()?, axes.next()?.ok()?];
        (axes.next().is_none() && point.iter().all(|v| v.is_finite())).then_some(point)
    }
}

/// A local skill-object prediction, identified by its server-owned graph and spawn node.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ObjectRequest {
    pub source: Id,
    pub node: i32,
    pub object: Id,
    pub type_id: u32,
    pub bound: bool,
    /// An unbound object's world position and rotation; a bound object's offset and no rotation.
    pub position: [f32; 3],
    pub rotation: [f32; 3],
}

impl ObjectRequest {
    pub fn actor(build: &Build, body: &[u8]) -> anyhow::Result<Id> {
        let mut r = Reader::new(body);
        if build.codec == Codec::Season3 { ensure!(r.int()? == 1, "unsupported skill-object actor count"); }
        r.raw_id()
    }

    pub fn parse(build: &Build, body: &[u8], player: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        if build.codec == Codec::Season3 {
            ensure!(r.int()? == 1, "unsupported skill-object actor count");
        }
        ensure!(r.raw_id()? == player, "skill object targets a different player");
        let source = r.raw_id()?;
        let node = r.int()?;
        if build.codec == Codec::Season3 {
            ensure!(!r.boolean()?, "unsupported skill-object header flags");
            ensure!(r.raw_id()? == player && r.raw_id()? == source && r.int()? == node,
                "skill-object headers disagree");
        }
        let pins = r.uint()?;
        ensure!(pins <= 32, "too many skill-object parameters");
        for _ in 0..pins { r.int()?; }
        ensure!(r.uint()? == pins, "skill-object parameter counts differ");
        for _ in 0..pins {
            let kind = r.string(128)?;
            let value = r.string(4096)?;
            // Parameters are validated but never executed or echoed; the server supplies its own state.
            let finite = |text: &str| text.parse::<f32>().is_ok_and(f32::is_finite);
            ensure!(match kind {
                "bool" => matches!(value, "true" | "false"),
                "float" => finite(value),
                "float3" => value.split(' ').filter(|part| !part.is_empty()).map(finite).collect::<Vec<_>>() == [true; 3],
                _ => false,
            }, "unsupported skill-object parameter");
        }
        let bound = r.boolean()?;
        let position = r.finite_vec3()?;
        let rotation = if bound {
            ensure!(r.int()? == -1, "skill object targets an unsupported bone");
            ensure!(r.raw_id()? == player, "skill object has a different owner");
            [0.; 3]
        } else {
            r.finite_vec3()?
        };
        let object = r.raw_id()?;
        let type_id = r.uint()?;
        r.finish()?;
        ensure!(object != Id::NULL && object.high != player.high, "invalid predicted skill-object ID");
        Ok(Self { source, node, object, type_id, bound, position, rotation })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartRequest {
    pub actor: Id,
    /// Main script resource and its two optional related resources.
    pub scripts: [Id; 3],
    pub instance: Id,
    pub arguments: Vec<Argument>,
    pub flags: u8,
    pub reused_instance: bool,
}

impl StartRequest {
    /// Whether this graph belongs to a use of the item `item_type`: its deploy info names it.
    pub fn deploys(&self, item_type: Id) -> bool {
        let named = format!("WeaponItemTypeUID = #{}", item_type.to_guid());
        self.arguments.iter().any(|argument| argument.type_name == "SkillScriptDeployInfoDataType" && argument.text.contains(&named))
    }

    /// Server starts use indexed IDs, announced before this frame.
    pub fn message(&self, ids: &IdTable, build: &Build) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        self.write(&mut w);
        w.into_message(build.events.skill_start)
    }

    pub(super) fn write(&self, w: &mut Writer) {
        for id in [self.actor, self.scripts[0], self.scripts[1], self.instance, self.scripts[2]] { w.id(id); }
        w.uint(self.arguments.len() as u32);
        for argument in &self.arguments {
            w.string(&argument.type_name);
            w.string(&argument.text);
        }
        w.byte(self.flags);
        w.boolean(self.reused_instance);
        w.empties(3);
    }

    /// Captured S3 client requests have empty graph-state collections. Nonempty state
    /// needs its own verified codec before the server can accept it.
    pub fn parse(body: &[u8], player: Id) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        let actor = r.raw_id()?;
        ensure!(actor == player, "skill request targets a different player");
        let primary = r.raw_id()?;
        let secondary = r.raw_id()?;
        let instance = r.raw_id()?;
        let tertiary = r.raw_id()?;
        ensure!(primary != Id::NULL, "skill request has no script");
        ensure!(instance != Id::NULL && instance != player && instance != primary, "invalid skill instance ID");
        let count = r.uint()?;
        ensure!(count <= 8, "too many skill arguments");
        let mut arguments = Vec::new();
        for _ in 0..count {
            arguments.push(Argument { type_name: r.string(128)?.to_owned(), text: r.string(4096)?.to_owned() });
        }
        let flags = r.byte()?;
        let reused_instance = r.boolean()?;
        ensure!(r.uint()? == 0, "skill graph bit state is not implemented");
        ensure!(r.uint()? == 0, "skill graph continuations are not implemented");
        ensure!(r.uint()? == 0, "skill graph value state is not implemented");
        r.finish()?;
        Ok(Self { actor, scripts: [primary, secondary, tertiary], instance, arguments, flags, reused_instance })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::season3;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn a_captured_mine_pickup_names_the_interaction_node_and_its_state() {
        for body in [fixture!("season3-mine-pickup-interaction-raw"), fixture!("season2-mine-pickup-interaction-raw")] {
            let interaction = Interaction::parse(&body, LOCAL_PLAYER).unwrap();
            assert_eq!((interaction.node, interaction.agent, interaction.state), (9192, LOCAL_PLAYER, Interaction::INTERACTED));
            for length in 0..body.len() { assert!(Interaction::parse(&body[..length], LOCAL_PLAYER).is_err()); }
            assert!(Interaction::parse(&body, Id::NULL).is_err());
        }
    }

    #[test]
    fn node_completion_includes_the_full_native_network_wrapper() {
        let body = fixture!("season3-skill-node-finished-raw");
        let expected = NodeFinished { instance: Id { low: 0xaacc2eb46aebed8c, high: 0x1096552128f89 }, node: 42785 };
        assert_eq!(NodeFinished::parse(&body, LOCAL_PLAYER).unwrap(), expected);
        for length in 0..body.len() { assert!(NodeFinished::parse(&body[..length], LOCAL_PLAYER).is_err()); }
        assert!(NodeFinished::parse(&body, Id::NULL).is_err());
        let mut extra = body.clone(); extra.push(0);
        assert!(NodeFinished::parse(&extra, LOCAL_PLAYER).is_err());
        // The original wrapper emits this suffix for flag=true and value=300.
        let extended = [&body[..body.len() - 2], &[1, 0xac, 2]].concat();
        assert_eq!(NodeFinished::parse(&extended, LOCAL_PLAYER).unwrap(), expected);
        let mut actors = body; actors[0] = 4;
        assert!(NodeFinished::parse(&actors, LOCAL_PLAYER).is_err());
    }

    #[test]
    fn unbound_grenade_requests_match_both_native_codecs() {
        for (build, body) in [(crate::build::season2(), fixture!("season2-grenade-object-request-raw")),
            (season3(), fixture!("season3-grenade-object-request-raw"))] {
            let request = ObjectRequest::parse(build, &body, LOCAL_PLAYER).unwrap();
            assert!(!request.bound);
            assert_eq!((request.node, request.type_id), (7699, 2471704738));
            for end in 0..body.len() { assert!(ObjectRequest::parse(build, &body[..end], LOCAL_PLAYER).is_err()); }
        }
    }

    #[test]
    fn local_skill_object_request_matches_the_native_season3_codec() {
        let build = season3();
        let body = fixture!("season3-aegis-object-request-raw");
        let request = ObjectRequest::parse(build, &body, LOCAL_PLAYER).unwrap();
        assert_eq!(request, ObjectRequest {
            source: Id::from_guid("00000000000001210000000100000000").unwrap(), node: 575,
            object: Id::from_guid("C25310436ADE47F20001095C56E4CCB7").unwrap(), type_id: 306684066, bound: true,
            position: request.position, rotation: request.rotation,
        });
        let empty = fixture!("season3-aegis-object-request-empty-raw");
        assert_eq!(ObjectRequest { position: request.position, ..ObjectRequest::parse(build, &empty, LOCAL_PLAYER).unwrap() }, request,
            "the original encoder, decoder and IsValid accept the empty parameter collections");
        for end in 0..body.len() { assert!(ObjectRequest::parse(build, &body[..end], LOCAL_PLAYER).is_err(), "{end}"); }
        assert!(ObjectRequest::parse(build, &body, Id::NULL).is_err());
        let mut extra = body.clone(); extra.push(0);
        assert!(ObjectRequest::parse(build, &extra, LOCAL_PLAYER).is_err());
        // S3's outer actor/source/node header must agree with the nested request.
        for at in [0, 1, 7, 14, 16, 17, 23, 30, 47] {
            let mut invalid = empty.clone(); invalid[at] ^= 1;
            assert!(ObjectRequest::parse(build, &invalid, LOCAL_PLAYER).is_err(), "field at {at}");
        }
        let mut unbound = empty.clone(); unbound[16] &= !2;
        assert!(!ObjectRequest::parse(build, &unbound, LOCAL_PLAYER).unwrap().bound);
        let mut non_finite = empty; non_finite[34..38].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(ObjectRequest::parse(build, &non_finite, LOCAL_PLAYER).is_err());
    }

    #[test]
    fn local_skill_object_request_matches_the_native_season2_capture() {
        let body = fixture!("season2-aegis-object-request-raw");
        let request = ObjectRequest::parse(crate::build::season2(), &body, LOCAL_PLAYER).unwrap();
        assert_eq!(request, ObjectRequest {
            source: Id::from_guid("00000000000001160000000100000000").unwrap(), node: 575,
            object: Id::from_guid("C25310436ADE3DF00000F4D16B2F6C94").unwrap(), type_id: 306684066, bound: true,
            position: request.position, rotation: request.rotation,
        });
        let empty = fixture!("season2-aegis-object-request-empty-raw");
        assert_eq!(ObjectRequest { position: request.position, ..ObjectRequest::parse(crate::build::season2(), &empty, LOCAL_PLAYER).unwrap() }, request,
            "the original encoder, decoder and IsValid also accept the empty parameter collections");
        for end in 0..body.len() { assert!(ObjectRequest::parse(crate::build::season2(), &body[..end], LOCAL_PLAYER).is_err(), "{end}"); }
        assert!(ObjectRequest::parse(crate::build::season2(), &body, Id::NULL).is_err());
        let mut extra = body.clone(); extra.push(0);
        assert!(ObjectRequest::parse(crate::build::season2(), &extra, LOCAL_PLAYER).is_err());
        // The native capture's three parameter IDs follow the actor, source and spawn node.
        let mut excessive = body.clone(); excessive[15] = 33;
        assert!(ObjectRequest::parse(crate::build::season2(), &excessive, LOCAL_PLAYER).is_err());
        let mut invalid_value = body;
        let at = invalid_value.windows(5).position(|bytes| bytes == b"false").unwrap();
        invalid_value[at..at + 5].copy_from_slice(b"null ");
        assert!(ObjectRequest::parse(crate::build::season2(), &invalid_value, LOCAL_PLAYER).is_err());
        let mut non_finite = empty.clone(); non_finite[18..22].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(ObjectRequest::parse(crate::build::season2(), &non_finite, LOCAL_PLAYER).is_err());
        let mut foreign_owner = empty.clone(); foreign_owner[31] ^= 1;
        assert!(ObjectRequest::parse(crate::build::season2(), &foreign_owner, LOCAL_PLAYER).is_err());
        let mut unbound = empty; unbound[17] = 0;
        assert!(!ObjectRequest::parse(crate::build::season2(), &unbound, LOCAL_PLAYER).unwrap().bound);
    }

    #[test]
    fn practice_refill_matches_both_original_start_codecs() {
        let script = crate::content::get().practice_zone.refill_script;
        let instance = Id { low: 0x7000001, high: 0x100000000 };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, script, instance]);
        let request = StartRequest { actor: LOCAL_PLAYER, scripts: [script, Id::NULL, Id::NULL], instance,
            arguments: Vec::new(), flags: 0, reused_instance: false };
        for build in crate::build::all() {
            let frame = Message::parse(&request.message(&ids, build)).unwrap();
            assert_eq!(frame.opcode, build.events.skill_start);
            // Original S2/S3 encoder, decoder and IsValid agree on this container.
            assert_eq!(frame.body, fixture!("practice-refill-start-indexed"));
        }
    }

    #[test]
    fn captured_frag_start_matches_the_original_s3_container_codec() {
        let frame = Message::parse(&fixture!("season3-frag-skill-start")).unwrap();
        assert_eq!(frame.opcode, 40);
        let request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let script = Id::from_guid("BCDE37F15FCA1CBF000EC09376FD3A7B").unwrap();
        let instance = Id::from_guid("C25310436AD3EF6500012C930D03DACC").unwrap();
        assert_eq!(request.scripts, [script, Id::NULL, Id::NULL]);
        assert_eq!(request.instance, instance);
        assert_eq!((request.flags, request.reused_instance), (1, false));
        assert_eq!(request.arguments.len(), 1);
        assert_eq!(request.arguments[0].type_name, "SkillScriptDeployInfoDataType");
        assert!(request.arguments[0].text.contains("ThrowId = 1, TimeLeftMS = 200308,"));

        // Original 1bf6f0 encoder output, with the typed-text boundary preserved.
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, script, instance]);
        assert_eq!(Message::parse(&request.message(&ids, season3())).unwrap().body, fixture!("season3-frag-skill-start-indexed"));
    }

    #[test]
    fn rejects_truncation_a_foreign_actor_and_unverified_graph_state() {
        let frame = Message::parse(&fixture!("season3-frag-skill-start")).unwrap();
        for end in 0..frame.body.len() {
            assert!(StartRequest::parse(&frame.body[..end], LOCAL_PLAYER).is_err(), "truncated at {end}");
        }
        let mut foreign = frame.body.clone();
        foreign[0] ^= 1;
        assert!(StartRequest::parse(&foreign, LOCAL_PLAYER).is_err());
        let mut graph_state = frame.body;
        *graph_state.last_mut().unwrap() = 1;
        assert!(StartRequest::parse(&graph_state, LOCAL_PLAYER).is_err());
    }
}
