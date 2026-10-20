//! Lifecycle of locally started equipment graphs whose item the server granted.

use crate::build::Season;
use crate::wire::{Id, IdTable, Writer};

use super::StartRequest;

const AEGIS: Id = Id { low: 0xd68b_02a4_5f6b_22dd, high: 0x0002_f702_ae7f_dd86 };
const AEGIS_EQUIP: Id = Id { low: 0xd68b_02a4_5f6b_22d7, high: 0x0002_f6fd_ad75_dec1 };
/// Original UltimateDuration_TankShield and the measured native charge capacity.
const DURATION_MS: u64 = 15_000;
pub const MAX_CHARGE: i32 = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EquippedSkill {
    pub item: Id,
    pub instance: Id,
    started_at: u64,
    last_charge: i32,
}

impl EquippedSkill {
    /// Match the observed graph against the granted ultimate, without executing client scripts.
    pub fn from_start(request: &StartRequest, skills: [(Id, Id); 2], now: u64) -> Option<Self> {
        let (item, item_type) = skills[0];
        (item_type == AEGIS && request.scripts == [AEGIS_EQUIP, AEGIS_EQUIP, Id::NULL]
            && request.arguments.is_empty() && request.flags == 0 && !request.reused_instance)
            .then_some(Self { item, instance: request.instance, started_at: now, last_charge: MAX_CHARGE })
    }

    pub fn expired(self, now: u64) -> bool { now >= self.started_at + DURATION_MS }

    /// Publish each percentage change; input frequency cannot change the drain rate.
    pub fn update(&mut self, now: u64) -> Option<i32> {
        let remaining = DURATION_MS.saturating_sub(now.saturating_sub(self.started_at));
        let charge = ((remaining * 100 / DURATION_MS) as i32) * (MAX_CHARGE / 100);
        if charge == self.last_charge { return None; }
        self.last_charge = charge;
        Some(charge)
    }

    /// False includes locally created instances in the native graph-cleanup queue.
    pub fn stop(self, actor: Id, ids: &IdTable, season: Season) -> Vec<u8> {
        let mut w = Writer::with_ids(ids);
        w.int(1);
        w.id(actor);
        w.id(self.instance);
        w.boolean(false);
        w.into_message(match season { Season::Season2 => 34, Season::Season3 => 37 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::world::LOCAL_PLAYER;
    use crate::wire::Message;

    #[test]
    fn captured_aegis_graph_requires_the_granted_ultimate_and_exact_resources() {
        let frame = Message::parse(&fixture!("season2-aegis-skill-start")).unwrap();
        let mut request = StartRequest::parse(&frame.body, LOCAL_PLAYER).unwrap();
        let item = Id { low: 0x10c, high: LOCAL_PLAYER.high };
        let granted = [(item, AEGIS), (Id::NULL, Id::NULL)];
        let skill = EquippedSkill::from_start(&request, granted, 1000).unwrap();
        assert_eq!((skill.item, skill.instance), (item, request.instance));
        assert!(EquippedSkill::from_start(&request, [(item, Id::NULL), granted[1]], 1000).is_none());
        request.scripts[1] = Id::NULL;
        assert!(EquippedSkill::from_start(&request, granted, 1000).is_none());
        request.scripts[1] = AEGIS_EQUIP;
        request.flags = 1;
        assert!(EquippedSkill::from_start(&request, granted, 1000).is_none());
        request.flags = 0;
        request.reused_instance = true;
        assert!(EquippedSkill::from_start(&request, granted, 1000).is_none());
    }

    #[test]
    fn unconditional_stop_matches_both_original_native_codecs() {
        let mut ids = IdTable::default();
        let instance = Id { low: 0x220, high: LOCAL_PLAYER.high };
        ids.add(&[Id::NULL, LOCAL_PLAYER, instance]);
        let skill = EquippedSkill { item: Id::NULL, instance, started_at: 0, last_charge: MAX_CHARGE };
        assert_eq!(skill.stop(LOCAL_PLAYER, &ids, Season::Season2), fixture!("season2-skill-stop-unconditional"));
        assert_eq!(skill.stop(LOCAL_PLAYER, &ids, Season::Season3), fixture!("season3-skill-stop-unconditional"));
    }

    #[test]
    fn charge_drains_over_fifteen_seconds_independently_of_input_rate() {
        let mut skill = EquippedSkill { item: Id::NULL, instance: Id::NULL, started_at: 1000, last_charge: MAX_CHARGE };
        assert_eq!(skill.update(1000), None);
        assert_eq!(skill.update(8500), Some(1000));
        assert_eq!(skill.update(8501), Some(980));
        assert_eq!(skill.update(8510), None);
        assert!(!skill.expired(15_999));
        assert!(skill.expired(16_000));
        assert_eq!(skill.update(16_000), Some(0));
    }
}
