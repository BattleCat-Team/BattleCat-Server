//! The visual state a client reports for its soldier. Reloading also needs the weapon's
//! ammunition and reload flag; forwarding its state bit alone does not start the weapon graph.

use anyhow::ensure;

use crate::{build::Build, wire::{Id, IdTable, Reader, Writer}};

const AIMING: u32 = 0x1;
const FIRING: u32 = 0x2;
const WINDING_UP: u32 = 0x800;
const RELOADING: u32 = 4;
/// S2 holds it while a melee swing plays; observers animate the swing from it (S3 reports no such bit).
const MELEE_SWING: u32 = 0x4000;
/// S3 reports each melee swing as this lone report field with one byte; observers animate the swing from it.
const MELEE_SWING_FIELD: u64 = 0x1000_0000_0000;
const IMPULSES: u32 = RELOADING | 0x1000_0000;
const RELAYED_BITS: u32 = AIMING | FIRING | RELOADING | 0x8 | 0x20 | 0x40 | 0x80 | 0x100 | 0x200 | 0x400 | WINDING_UP | 0x2000 | MELEE_SWING | 0x1_0000
    | 0x8_0000 | 0x20_0000 | 0x40_0000 | 0x100_0000 | 0x200_0000 | 0x400_0000 | 0x1000_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Reload {
    clip: i32,
    reserve: i32,
    flag: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct AgentState {
    changed: u32,
    values: u32,
    reload: Option<Reload>,
    /// The soldier a melee swing targets (mask 0x10000); observers play the swing from it. An impulse, never kept.
    melee: Option<Id>,
    /// S3's swing field value. An impulse, never kept.
    swing: Option<u8>,
}

impl AgentState {
    pub fn clear(&mut self) {
        self.values = 0;
        self.reload = None;
    }
    pub fn merge(&mut self, update: Self) {
        // Native handlers consume these bits as triggers, without a matching false update.
        // Relay them live, but never restart an old reload when an observer joins.
        let changed = update.changed & !IMPULSES;
        self.changed |= changed;
        self.values = self.values & !changed | update.values & !IMPULSES;
    }

    pub fn snapshot(&self, build: &Build, entity: Id, ids: &IdTable) -> Vec<u8> {
        let mask = u64::from(self.changed != 0) | if self.reload.is_some() { 0x41000 } else { 0 } | if self.melee.is_some() { 0x10000 } else { 0 }
            | if self.swing.is_some() { MELEE_SWING_FIELD } else { 0 };
        if mask == 0 { return Vec::new() }
        let mut w = Writer::with_ids(ids);
        w.id(entity);
        w.byte(2);
        w.u64(mask);
        if self.changed != 0 {
            w.uint(self.changed);
            w.uint(self.values);
        }
        if let Some(reload) = self.reload {
            w.int(reload.clip);
            w.int(reload.reserve);
        }
        if let Some(target) = self.melee { w.id(target); }
        if let Some(reload) = self.reload { w.boolean(reload.flag); }
        if let Some(swing) = self.swing { w.byte(swing); }
        w.into_message(build.events.health_snapshot)
    }

    /// The state as another client names the melee target.
    pub fn translated(self, translate: impl Fn(Id) -> Option<Id>) -> Option<Self> {
        Some(Self { melee: match self.melee { Some(target) => Some(translate(target)?), None => None }, ..self })
    }

    pub fn is_aiming(&self) -> bool {
        self.values & AIMING != 0
    }
}

/// Attribute-bonus type `Percentage` (enum: `FlatValue = 0, Modifier = 1, Percentage = 2`).
const BONUS_PERCENTAGE: u8 = 2;

/// Replicates server-side attribute bonuses to `entity` via `health_snapshot` part 1
/// (`sub_7FF72C8404F0` -> `sub_7FF72C3F7A40`, serialized by `sub_7FF72D37B9F0`).
/// `SkillScript:AddAttributeBonus` is server-only on the client, so passives like Highwaymen's
/// Revved Reload need their `WeaponRPMModBonus` / `WeaponReloadTimeMSModBonus` bonuses replicated
/// explicitly. Sending `0.0` for an existing `(source, attribute)` removes it in `sub_7FF72D4BA330`.
pub fn attribute_bonuses(build: &Build, entity: Id, source: Id, bonuses: &[(Id, f32)], ids: &mut IdTable) -> Vec<u8> {
    let mut to_announce = Vec::with_capacity(bonuses.len() + 2);
    to_announce.push(entity);
    to_announce.push(source);
    to_announce.extend(bonuses.iter().map(|&(attr, _)| attr));
    let mut frames = super::events::announce(build, ids, &to_announce);
    let mut w = Writer::with_ids(ids);
    w.id(entity);
    w.byte(1);
    w.uint(0);
    w.uint(1);
    w.id(source);
    w.uint(u32::try_from(bonuses.len()).expect("attribute bonus count"));
    for &(attribute, value) in bonuses {
        w.id(attribute);
        w.byte(BONUS_PERCENTAGE);
        w.boolean(false);
        w.float(value);
    }
    w.uint(0);
    frames.extend(w.into_message(build.events.health_snapshot));
    frames
}

/// The report a client sends as it starts reloading: the reload bit with the weapon's clip and reserve.
pub fn reload_report(player: Id, clip: i32, reserve: i32) -> Vec<u8> {
    let mut w = Writer::default();
    w.raw_id(player);
    w.byte(2);
    w.u64(0x41001);
    w.uint(RELOADING);
    w.uint(RELOADING);
    w.int(clip);
    w.int(reserve);
    w.boolean(false);
    w.into_bytes()
}

/// The report a client sends as it starts or stops aiming down sights.
pub fn aim_report(player: Id, aiming: bool) -> Vec<u8> {
    let mut w = Writer::default();
    w.raw_id(player);
    w.byte(2);
    w.u64(1);
    w.uint(AIMING);
    w.uint(if aiming { AIMING } else { 0 });
    w.into_bytes()
}

/// Killstar reports the trigger and wind-up separately: the trigger is released before spin-down completes.
pub fn windup_report(player: Id, previous: (bool, bool), current: (bool, bool)) -> Vec<u8> {
    let mut w = Writer::default();
    w.raw_id(player);
    w.byte(2);
    w.u64(1);
    let bits = |(trigger, windup)| u32::from(trigger) * FIRING | u32::from(windup) * WINDING_UP;
    let changed = bits(previous) ^ bits(current);
    w.uint(changed);
    w.uint(bits(current) & changed);
    w.into_bytes()
}

/// The start or end of a melee swing, from which observers animate it: S3's lone swing field, S2's state bit.
pub fn melee_report(build: &Build, player: Id, swinging: bool) -> Vec<u8> {
    let mut w = Writer::default();
    w.raw_id(player);
    w.byte(2);
    if build.codec == crate::build::Codec::Season3 {
        w.u64(MELEE_SWING_FIELD);
        w.byte(u8::from(swinging));
    } else {
        w.u64(1);
        w.uint(MELEE_SWING);
        w.uint(if swinging { MELEE_SWING } else { 0 });
    }
    w.into_bytes()
}

pub fn report(body: &[u8], player: Id) -> anyhow::Result<Option<AgentState>> {
    let mut r = Reader::new(body);
    ensure!(r.raw_id()? == player, "agent report for another agent");
    let parts = r.byte()?;
    ensure!(parts & 1 == 0, "unsupported agent report part 1");
    if parts & 2 == 0 { return Ok(None) }
    let mask = r.u64()?;
    let (changed, values) = if mask & 1 != 0 {
        let changed = r.uint()? & RELAYED_BITS;
        (changed, r.uint()? & changed)
    } else { (0, 0) };
    let mut melee = None;
    let mut swing = None;
    let reload = if values & RELOADING != 0 {
        ensure!(mask & 0x41000 == 0x41000, "reload report lacks its weapon fields");
        skip_before_ammunition(&mut r, mask)?;
        let clip = r.int()?;
        let reserve = r.int()?;
        ensure!(clip >= 0 && reserve >= 0, "negative reload ammunition");
        if mask & 0x8000000000 != 0 { r.byte()?; }
        if mask & 0x2000 != 0 { r.u16()?; r.u16()?; }
        if mask & 0x4000 != 0 {
            let count = r.uint()?;
            ensure!(count <= 0x2000, "agent report collection too large");
            r.bytes(count as usize * 4)?;
        }
        if mask & 0x10000 != 0 { melee = Some(r.raw_id()?); }
        if mask & 0x20000 != 0 { r.boolean()?; r.byte()?; }
        Some(Reload { clip, reserve, flag: r.boolean()? })
    } else {
        // Without a reload only a lone swing target or S3 swing is read; their place among other groups is unknown.
        if mask & 0x10000 != 0 && mask & !0x10001 == 0 { melee = Some(r.raw_id()?); }
        if mask == MELEE_SWING_FIELD { swing = Some(r.byte()?); }
        None
    };
    Ok((changed != 0 || melee.is_some() || swing.is_some()).then_some(AgentState { changed, values, reload, melee, swing }))
}

/// Both PC codecs put these optional fields before the reload group, in this order.
fn skip_before_ammunition(r: &mut Reader, mask: u64) -> anyhow::Result<()> {
    if mask & 2 != 0 { r.finite_vec3()?; r.raw_id()?; }
    if mask & 0x14 != 0 { r.i64()?; }
    if mask & 4 != 0 {
        for _ in 0..5 { r.raw_id()?; }
        r.boolean()?;
        r.int()?; r.int()?;
        r.raw_id()?; r.raw_id()?;
        r.finite_vec3()?; r.finite_vec3()?;
        if r.byte()? != 0 { r.byte()?; }
    }
    if mask & 8 != 0 { r.raw_id()?; }
    for field in [0x10, 0x10, 0x8000, 0x400000000, 0x20, 0x40, 0x80, 0x100, 0x4000000000] {
        if mask & field != 0 { r.int()?; }
    }
    if mask & 0x200 != 0 { r.raw_id()?; }
    if mask & 0x400 != 0 { r.int()?; }
    if mask & 0x800 != 0 { r.raw_id()?; r.raw_id()?; }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build::{season2, season3}, game::world::LOCAL_PLAYER, wire::Message};

    fn captured(tail: &str) -> Vec<u8> {
        let mut w = Writer::default();
        w.raw_id(LOCAL_PLAYER);
        let mut body = w.into_bytes();
        body.extend(crate::wire::hex::decode(tail).unwrap());
        body
    }

    #[test]
    fn reload_matches_both_native_encoders_decoders_and_validators() {
        let state = report(&captured("0281a0100404082800"), LOCAL_PLAYER).unwrap().unwrap();
        assert_eq!(state.reload, Some(Reload { clip: 4, reserve: 20, flag: false }));
        let entity = Id { low: 0x20001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        for build in [season2(), season3()] {
            let message = Message::parse(&state.snapshot(build, entity, &ids)).unwrap();
            assert_eq!(message.opcode, build.events.health_snapshot);
            assert_eq!(message.body, fixture!("agent-reload-snapshot-raw"));
        }
    }

    #[test]
    fn a_built_reload_report_is_the_clients_own() {
        assert_eq!(reload_report(LOCAL_PLAYER, 4, 20), captured("0281a0100404082800"));
    }

    #[test]
    fn late_observers_keep_continuous_state_without_replaying_reload_impulses() {
        let reload = report(&captured("0281a0100404082800"), LOCAL_PLAYER).unwrap().unwrap();
        let mut state = AgentState::default();
        state.merge(reload);
        assert_eq!(state, AgentState::default());
        let aim = report(&captured("02010101"), LOCAL_PLAYER).unwrap().unwrap();
        state.merge(aim);
        state.merge(reload);
        assert_eq!((state.changed, state.values), (1, 1));
        assert!(state.reload.is_none());
        state.merge(AgentState { changed: 0x1000_0000, values: 0x1000_0000, reload: None, melee: None, swing: None });
        assert_eq!((state.changed, state.values), (1, 1));
        state.merge(report(&captured("02010400"), LOCAL_PLAYER).unwrap().unwrap());
        assert_eq!((state.changed, state.values), (1, 1));
        assert!(state.reload.is_none());
        state.clear();
        assert_eq!((state.changed, state.values), (1, 0));
    }

    #[test]
    fn a_melee_swing_is_relayed_once_with_the_receivers_target() {
        let target = Id { low: 0x30000, ..LOCAL_PLAYER };
        let swing = report(&captured("02808004808080801080800c"), LOCAL_PLAYER).unwrap().unwrap();
        let mut state = AgentState::default();
        state.merge(swing);
        assert_eq!(state, AgentState::default(), "late observers get no old swing");
        let entity = Id { low: 0x20001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity, target]);
        let seen = swing.translated(|id| (id == target).then_some(LOCAL_PLAYER)).unwrap();
        let message = Message::parse(&seen.snapshot(season2(), entity, &ids)).unwrap();
        let mut expected = Writer::with_ids(&ids);
        expected.id(entity);
        expected.byte(2);
        expected.u64(0x10000);
        expected.id(LOCAL_PLAYER);
        assert_eq!(message.body, expected.into_bytes());
        assert!(swing.translated(|_| None).is_none());
    }

    #[test]
    fn a_bots_melee_report_is_the_clients_own() {
        // A live client's swing start and end.
        assert_eq!(melee_report(season3(), LOCAL_PLAYER, true), captured("028080808080800401"));
        assert_eq!(melee_report(season3(), LOCAL_PLAYER, false), captured("028080808080800400"));
        let s2 = report(&melee_report(season2(), LOCAL_PLAYER, true), LOCAL_PLAYER).unwrap().unwrap();
        assert_eq!((s2.changed, s2.values), (MELEE_SWING, MELEE_SWING));
    }

    #[test]
    fn an_s3_melee_swing_is_relayed_once() {
        let swing = report(&captured("028080808080800401"), LOCAL_PLAYER).unwrap().unwrap();
        let mut state = AgentState::default();
        state.merge(swing);
        assert_eq!(state, AgentState::default(), "late observers get no old swing");
        let entity = Id { low: 0x20001, ..LOCAL_PLAYER };
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, entity]);
        let message = Message::parse(&swing.snapshot(season3(), entity, &ids)).unwrap();
        let mut expected = Writer::with_ids(&ids);
        expected.id(entity);
        expected.byte(2);
        expected.u64(MELEE_SWING_FIELD);
        expected.byte(1);
        assert_eq!(message.body, expected.into_bytes());
    }

    #[test]
    fn incomplete_reload_reports_are_rejected() {
        for tail in ["02010404", "02812004040828", "0281a01004040828", "0281a0100404012800"] {
            assert!(report(&captured(tail), LOCAL_PLAYER).is_err(), "{tail}");
        }
    }

    #[test]
    fn reload_fields_follow_other_snapshot_groups_and_share_their_bool_stream() {
        let state = report(&fixture!("agent-reload-report-raw"), LOCAL_PLAYER).unwrap().unwrap();
        assert_eq!((state.changed, state.values), (6, 6));
        assert_eq!(state.reload, Some(Reload { clip: 4, reserve: 20, flag: true }));
    }

    #[test]
    fn aiming_and_other_independent_bits_keep_their_values_and_filter_unused_bits() {
        let state = |tail| report(&captured(tail), LOCAL_PLAYER).unwrap();
        assert_eq!(state("02010202"), Some(AgentState { changed: 2, values: 2, reload: None, melee: None, swing: None }));
        assert_eq!(state("0201808001808001"), Some(AgentState { changed: MELEE_SWING, values: MELEE_SWING, reload: None, melee: None, swing: None }));
        assert_eq!(state("02010200"), Some(AgentState { changed: 2, values: 0, reload: None, melee: None, swing: None }));
        assert_eq!(state("020181808080028180808002"), Some(AgentState { changed: 1, values: 1, reload: None, melee: None, swing: None }));
        assert_eq!(state("0601808002000101"), None);
        let target = Id { low: 0x30000, ..LOCAL_PLAYER };
        assert_eq!(state("02808004808080801080800c"), Some(AgentState { changed: 0, values: 0, reload: None, melee: Some(target), swing: None }));
        let mut wrong = Writer::default();
        wrong.raw_id(Id { low: 2, ..LOCAL_PLAYER });
        assert!(report(&wrong.into_bytes(), LOCAL_PLAYER).is_err());
    }

    #[test]
    fn firing_reports_do_not_toggle_aiming() {
        let mut state = AgentState::default();
        let captured_update = |tail| report(&captured(tail), LOCAL_PLAYER).unwrap().unwrap();
        // Native left mouse, right mouse, and combined reports with the accompanying draw impulse.
        state.merge(captured_update("020182108210"));
        assert!(!state.is_aiming());
        state.merge(captured_update("020181808080028180808002"));
        state.merge(captured_update("02010200"));
        assert!(state.is_aiming());
        state.merge(captured_update("020183808080028380808002"));
        assert!(state.is_aiming());
        state.merge(captured_update("020183808080028080808002"));
        assert!(!state.is_aiming());
        assert_eq!(aim_report(LOCAL_PLAYER, true), captured("02010101"));
        assert_eq!(aim_report(LOCAL_PLAYER, false), captured("02010100"));
        assert_eq!(windup_report(LOCAL_PLAYER, (false, false), (true, true)), captured("020182108210"));
        assert_eq!(windup_report(LOCAL_PLAYER, (true, true), (false, true)), captured("02010200"));
        assert_eq!(windup_report(LOCAL_PLAYER, (false, true), (false, false)), captured("0201801000"));
    }

    #[test]
    fn attribute_bonuses_encodes_percentage_entries_in_part_one() {
        let source = Id::from_guid("D6785269615CB33D0006A48CDDB993DD").unwrap();
        let rpm = Id::from_guid("43A2C97052209A23000004DC3D85D0C7").unwrap();
        let reload = Id::from_guid("43A2C97052209A23000004DB8AF701B4").unwrap();
        let mut ids = IdTable::default();
        ids.add(&[Id::NULL, LOCAL_PLAYER, source, rpm, reload]);
        for build in [season2(), season3()] {
            let bytes = attribute_bonuses(build, LOCAL_PLAYER, source, &[(rpm, 0.075), (reload, 0.15)], &mut ids);
            let message = Message::parse(&bytes).unwrap();
            assert_eq!(message.opcode, build.events.health_snapshot);
            let mut r = Reader::new(&message.body);
            assert_eq!(r.uint().unwrap(), ids.index(LOCAL_PLAYER).unwrap());
            assert_eq!(r.byte().unwrap(), 1);
            assert_eq!(r.uint().unwrap(), 0);
            assert_eq!(r.uint().unwrap(), 1);
            assert_eq!(r.uint().unwrap(), ids.index(source).unwrap());
            assert_eq!(r.uint().unwrap(), 2);
            assert_eq!(r.uint().unwrap(), ids.index(rpm).unwrap());
            assert_eq!(r.byte().unwrap(), 2);
            assert!(!r.boolean().unwrap());
            assert_eq!(r.f32().unwrap(), 0.075);
            assert_eq!(r.uint().unwrap(), ids.index(reload).unwrap());
            assert_eq!(r.byte().unwrap(), 2);
            assert!(!r.boolean().unwrap());
            assert_eq!(r.f32().unwrap(), 0.15);
            assert_eq!(r.uint().unwrap(), 0);
            r.finish().unwrap();
        }
    }
}
