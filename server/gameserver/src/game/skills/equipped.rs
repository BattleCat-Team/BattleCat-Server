//! Ultimates the client equips (mechanic "equipped-timed"), such as Aegis: the server
//! acknowledges the client's predicted equipment graph, starts its child graph, confirms
//! the local object prediction (the Aegis dome), drains the charge and ends the use.

use crate::build::Build;
use crate::content::{self, AreaHeal, DeployedField, EquippedTimed, Mechanic};
use crate::game::object_state;
use crate::wire::{Id, IdTable};

use super::{Argument, ObjectRequest, StartRequest};

/// A running ultimate of the mechanic "deployed-field". The client's own start runs its graph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub instance: Id,
    item_type: Id,
    position: [f32; 3],
    deploy_at: u64,
    deployed: bool,
    until: u64,
    field: DeployedField,
}

impl Field {
    /// The granted ultimate's item type and mechanic when the client deployed it. The deployment
    /// data stays the client's; the server builds its own.
    pub fn matches(request: &StartRequest, skills: [(Id, Id); 2]) -> Option<(Id, DeployedField)> {
        let (_, item_type) = skills[0];
        let Some(Mechanic::DeployedField(field)) = content::get().ability(item_type)?.mechanic else { return None };
        (request.scripts == [field.deploy_script, field.equip_script, field.equip_script]
            && request.flags == field.flags && !request.reused_instance)
            .then_some((item_type, field))
    }

    pub fn accepted(item_type: Id, field: DeployedField, instance: Id, position: [f32; 3], now: u64) -> Self {
        let deploy_at = now + field.activation.timeout_ms;
        Self { instance, item_type, position, deploy_at, deployed: false, until: deploy_at + field.duration_ms, field }
    }

    /// Resources the deployment's start references, in announcement order.
    pub fn resources(self) -> [Id; 2] {
        [self.field.deploy_script, self.field.equip_script]
    }

    pub fn start(self, actor: Id, instance: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        let [x, y, z] = self.position;
        let text = format!(
            "{{ BodyPartUID = #00000000000000000000000000000000, HitEntity = #00000000000000000000000000000000, \
            HitEntityTransform = {{ 1 0 0 0, 0 1 0 0, 0 0 1 0, 0 0 0 1, }}, HitSurfaceNormal = 0 0 0, ThrowId = 0, \
            TimeLeftMS = 0, TrajectoryDirectionOnEnd = 0 0 0, \
            Transform = {{ 1 0 0 {x}, 0 1 0 {y}, 0 0 1 {z}, 0 0 0 1, }}, Type = \"Quick\", \
            WeaponItemTypeUID = #{}, myDeploymentTimestamp = l0, myFireEventIndex = 0, \
            myInitialOrientation = 0 0 0, myOvercooked = false, myTimedOut = false, }}", self.item_type.to_guid());
        let equip = self.field.equip_script;
        StartRequest { actor, scripts: [self.field.deploy_script, equip, equip], instance,
            arguments: vec![Argument { type_name: "SkillScriptDeployInfoDataType".to_owned(), text }],
            flags: self.field.flags, reused_instance: false }.message(ids, build)
    }

    pub fn expired(self, now: u64) -> bool { now >= self.until }

    pub fn deployed(self) -> bool { self.deployed }
    pub fn deploy_at(self) -> u64 { self.deploy_at }
    pub fn deploy_node(self) -> i32 { self.field.activation.deploy_node }
    pub fn item_type(self) -> Id { self.item_type }

    /// The authored animation event ends protection and starts the field's lifetime.
    pub fn deploy(&mut self, now: u64) -> bool {
        if self.deployed { return false; }
        self.deployed = true;
        self.until = now.min(self.deploy_at) + self.field.duration_ms;
        true
    }

    pub fn minimum_health(self, maximum: f32, now: u64) -> f32 {
        if self.deployed || now >= self.deploy_at { return 0.; }
        maximum + self.field.area_heal.health_bonus.map_or(0, |bonus| bonus.amount) as f32
            - self.field.activation.minimum_health_margin as f32
    }

    pub fn stop(self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        super::stop(build, actor, self.instance, ids)
    }

    pub fn charge(self) -> i32 { self.field.charge }

    pub fn area_heal(self, now: u64) -> Option<(AreaHeal, u64, [f32; 3])> {
        if !self.deployed || self.expired(now) { return None; }
        Some((self.field.area_heal, self.until - now, self.position))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EquippedSkill {
    pub item: Id,
    pub instance: Id,
    child: Id,
    /// Absent while waiting for the local prediction request.
    object: Option<Id>,
    started_at: u64,
    last_charge: i32,
    timed: EquippedTimed,
}

impl EquippedSkill {
    /// The granted ultimate when the observed graph is its equipment graph, without executing
    /// client scripts.
    pub fn matches(request: &StartRequest, skills: [(Id, Id); 2]) -> Option<(Id, EquippedTimed)> {
        let (item, item_type) = skills[0];
        let Some(Mechanic::EquippedTimed(timed)) = content::get().ability(item_type)?.mechanic else { return None };
        (request.scripts == [timed.equip_script, timed.equip_script, Id::NULL]
            && request.arguments.is_empty() && request.flags == 0 && !request.reused_instance)
            .then_some((item, timed))
    }

    pub fn accepted(item: Id, instance: Id, timed: EquippedTimed, now: u64, child: Id) -> Self {
        Self { item, instance, child, object: None, started_at: now, last_charge: timed.charge, timed }
    }

    /// Resources the use's server events reference, in announcement order.
    pub fn resources(self) -> [Id; 2] {
        [self.timed.object.script, self.child]
    }

    /// The client predicts the object after the child starts; on_object confirms its UID.
    pub fn spawn(self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        let equip = self.timed.equip_script;
        // Native child graphs inherit their equipment resource for HUD lookup.
        StartRequest { actor, scripts: [self.timed.object.script, equip, equip], instance: self.child,
            arguments: Vec::new(), flags: 0, reused_instance: false }.message(ids, build)
    }

    /// Adopt the local prediction into persistent state, so expiry removes that same object.
    pub fn on_object(&mut self, request: &ObjectRequest, actor: Id, ids: &mut IdTable, build: &Build) -> anyhow::Result<Option<Vec<u8>>> {
        anyhow::ensure!(request.source == self.child && request.node == self.timed.object.spawn_node
            && request.type_id == self.timed.object.type_id && request.bound, "skill object does not match the active ultimate");
        if self.object == Some(request.object) { return Ok(None); }
        anyhow::ensure!(self.object.is_none(), "the active ultimate already has an object");
        anyhow::ensure!(ids.index(request.object).is_none(), "predicted skill-object ID is already in use");
        Ok(Some(self.attach(request.object, actor, ids, build)))
    }

    /// Attaches `object` to the ultimate's child graph in persistent state.
    pub fn attach(&mut self, object: Id, actor: Id, ids: &mut IdTable, build: &Build) -> Vec<u8> {
        let mut frames = crate::game::events::announce(build, ids, &[object]);
        frames.extend(object_state::attached_skill_object(build, object, &self.timed.object, actor, self.child, ids));
        self.object = Some(object);
        frames
    }

    pub fn object(self) -> Option<Id> { self.object }
    pub fn child(self) -> Id { self.child }

    /// Remote nodes request the server-owned object by source, rather than authorizing a second one.
    pub fn requested_object(self, request: &ObjectRequest, actor: Id, ids: &IdTable, build: &Build) -> anyhow::Result<Option<Vec<u8>>> {
        anyhow::ensure!(request.source == self.child && request.node == self.timed.object.spawn_node
            && request.type_id == self.timed.object.type_id, "skill object does not match the remote ultimate");
        Ok(self.object.map(|object| object_state::attached_skill_object(build, object, &self.timed.object, actor, self.child, ids)))
    }

    /// The start this use accepted, as `matches` requires it.
    pub fn start_request(self, actor: Id) -> StartRequest {
        StartRequest { actor, scripts: [self.timed.equip_script, self.timed.equip_script, Id::NULL], instance: self.instance,
            arguments: Vec::new(), flags: 0, reused_instance: false }
    }

    /// The same use under another client's graph instances, before its object exists.
    pub fn with_instances(self, instance: Id, child: Id) -> Self {
        Self { instance, child, object: None, ..self }
    }

    pub fn without_object(self) -> Self {
        Self { object: None, ..self }
    }

    /// The ultimate's full charge.
    pub fn charge(self) -> i32 { self.timed.charge }

    pub fn expired(self, now: u64) -> bool { now >= self.started_at + self.timed.duration_ms }

    /// Publish each percentage change; input frequency cannot change the drain rate.
    pub fn update(&mut self, now: u64) -> Option<i32> {
        let duration = self.timed.duration_ms;
        let remaining = duration.saturating_sub(now.saturating_sub(self.started_at));
        let charge = ((remaining * 100 / duration) as i32) * (self.timed.charge / 100);
        if charge == self.last_charge { return None; }
        self.last_charge = charge;
        Some(charge)
    }

    /// Ends the equipment graph. The child graph ends itself: its destroy path (expiry, weapon
    /// change, death) plays the break effect, and stopping it there left a dome behind in S2.
    pub fn stop(self, actor: Id, ids: &IdTable, build: &Build) -> Vec<u8> {
        super::stop(build, actor, self.instance, ids)
    }

    /// Removes the same object that was spawned or confirmed for this use.
    pub fn remove_object(self, ids: &IdTable, build: &Build) -> Vec<u8> {
        self.object.map_or_else(Vec::new, |object| object_state::remove_skill_object(build, object, ids))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{season2, season3};
    use crate::content::items::{self, AEGIS};
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::{FrameReader, Message};

    fn frames(bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut reader = FrameReader::default();
        reader.push(bytes);
        std::iter::from_fn(|| reader.next_frame().unwrap()).collect()
    }

    fn opcodes(frames: &[Vec<u8>]) -> Vec<u16> {
        frames.iter().map(|frame| Message::parse(frame).unwrap().opcode).collect()
    }

    fn skill(started_at: u64) -> EquippedSkill {
        let id = |low| Id { low, high: LOCAL_PLAYER.high };
        EquippedSkill::accepted(Id::NULL, id(0x220), items::equipped_timed(), started_at, id(0x221))
    }

    #[test]
    fn a_captured_field_deployment_needs_the_granted_ultimate_and_keeps_its_area_where_it_began() {
        let frame = Message::parse(&fixture!("season3-supremo-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let item = Id { low: 0x10c, high: LOCAL_PLAYER.high };
        let supremo = Id::from_guid("D67852696238E74E0002BB4D2BB8C7B7").unwrap();
        let (item_type, field) = Field::matches(&request, [(item, supremo), (Id::NULL, Id::NULL)]).unwrap();
        assert_eq!(item_type, supremo);
        assert!(Field::matches(&request, [(item, AEGIS), (Id::NULL, Id::NULL)]).is_none());
        request.flags = 0;
        assert!(Field::matches(&request, [(item, supremo), (Id::NULL, Id::NULL)]).is_none());
        let mut use_ = Field::accepted(item_type, field, item, [1., 2., 3.], 1000);
        assert!(use_.area_heal(1499).is_none(), "the activation animation does not heal yet");
        use_.deploy(1500);
        let (heal, remaining, at) = use_.area_heal(1500).unwrap();
        assert_eq!((heal.radius, remaining, at), (6., field.duration_ms, [1., 2., 3.]));
        assert!(use_.area_heal(1500 + field.duration_ms).is_none());
        let instance = Id { low: 0x201, high: LOCAL_PLAYER.high };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER]);
        ids.add(&use_.resources());
        ids.add(&[instance]);
        let frames = frames(&use_.start(LOCAL_PLAYER, instance, &ids, season3()));
        assert_eq!(opcodes(&frames), [season3().events.skill_start]);
    }

    #[test]
    fn captured_aegis_graph_requires_the_granted_ultimate_and_exact_resources() {
        let frame = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let item = Id { low: 0x10c, high: LOCAL_PLAYER.high };
        let granted = [(item, AEGIS), (Id::NULL, Id::NULL)];
        assert_eq!(EquippedSkill::matches(&request, granted), Some((item, items::equipped_timed())));
        assert!(EquippedSkill::matches(&request, [(item, Id::NULL), granted[1]]).is_none());
        request.scripts[1] = Id::NULL;
        assert!(EquippedSkill::matches(&request, granted).is_none());
        request.scripts[1] = items::equipped_timed().equip_script;
        request.flags = 1;
        assert!(EquippedSkill::matches(&request, granted).is_none());
        request.flags = 0;
        request.reused_instance = true;
        assert!(EquippedSkill::matches(&request, granted).is_none());
    }

    #[test]
    fn dome_starts_its_child_graph_without_duplicating_the_local_prediction() {
        let skill = skill(0);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, items::equipped_timed().equip_script, skill.instance]);
        ids.add(&skill.resources());
        for build in [season2(), season3()] {
            let frames = frames(&skill.spawn(LOCAL_PLAYER, &ids, build));
            assert_eq!(opcodes(&frames), [build.events.skill_start]);
            let equip = items::equipped_timed().equip_script;
            let start = StartRequest { actor: LOCAL_PLAYER, scripts: [items::equipped_timed().object.script, equip, equip],
                instance: skill.child, arguments: Vec::new(), flags: 0, reused_instance: false };
            assert_eq!(frames[0], start.message(&ids, build));
        }
    }

    #[test]
    fn stop_and_removal_match_the_original_codecs() {
        let mut skill = skill(0);
        let object = Id { low: 0x222, high: LOCAL_PLAYER.high };
        skill.object = Some(object);
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, skill.instance]);
        ids.add(&[object]);
        ids.add(&skill.resources());
        for (build, fixture) in [(season2(), fixture!("season2-skill-stop-unconditional")),
                                 (season3(), fixture!("season3-skill-stop-unconditional"))] {
            assert_eq!(skill.stop(LOCAL_PLAYER, &ids, build), fixture);
            assert_eq!(opcodes(&frames(&skill.remove_object(&ids, build))), [build.events.object_removal]);
        }
    }

    #[test]
    fn a_local_prediction_becomes_the_only_object_that_expiry_removes() {
        for build in [season2(), season3()] {
            let mut skill = skill(0);
            let mut ids = IdTable::default();
            ids.add(&[Id::NULL, LOCAL_PLAYER, items::equipped_timed().equip_script, skill.instance]);
            ids.add(&skill.resources());
            assert_eq!(opcodes(&frames(&skill.spawn(LOCAL_PLAYER, &ids, build))), [build.events.skill_start]);
            assert!(skill.remove_object(&ids, build).is_empty());
            let mut request = ObjectRequest::parse(season2(), &fixture!("season2-aegis-object-request-raw"), LOCAL_PLAYER).unwrap();
            request.source = skill.child;
            let count = ids.next_index();
            for bad in [ObjectRequest { source: Id::NULL, ..request }, ObjectRequest { node: 576, ..request },
                        ObjectRequest { type_id: 1, ..request }, ObjectRequest { object: skill.instance, ..request }] {
                let before = skill;
                assert!(skill.on_object(&bad, LOCAL_PLAYER, &mut ids, build).is_err());
                assert_eq!(skill, before);
                assert_eq!(ids.next_index(), count);
            }
            let reply = skill.on_object(&request, LOCAL_PLAYER, &mut ids, build).unwrap().unwrap();
            assert_eq!(opcodes(&frames(&reply)), [build.events.id_table, build.events.object_state]);
            assert_eq!(ids.next_index(), count + 1);
            assert!(skill.on_object(&request, LOCAL_PLAYER, &mut ids, build).unwrap().is_none());
            let expected = object_state::remove_skill_object(build, request.object, &ids);
            assert_eq!(skill.remove_object(&ids, build), expected);
            let other = ObjectRequest { object: Id { low: request.object.low + 1, ..request.object }, ..request };
            assert!(skill.on_object(&other, LOCAL_PLAYER, &mut ids, build).is_err());
            assert_eq!(ids.next_index(), count + 1, "a second request cannot reserve another object ID");
        }
    }

    #[test]
    fn charge_drains_over_fifteen_seconds_independently_of_input_rate() {
        let mut skill = skill(1000);
        assert_eq!(skill.update(1000), None);
        assert_eq!(skill.update(8500), Some(1000));
        assert_eq!(skill.update(8501), Some(980));
        assert_eq!(skill.update(8510), None);
        assert!(!skill.expired(15_999));
        assert!(skill.expired(16_000));
        assert_eq!(skill.update(16_000), Some(0));
    }
}
