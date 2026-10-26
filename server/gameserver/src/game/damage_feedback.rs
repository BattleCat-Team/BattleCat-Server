//! Native damage notifications feed the client's existing CombatFeedback HUD and audio.

use crate::{build::{Build, Codec}, content::TargetPart, wire::{Id, IdTable, Writer}};

pub struct Hit {
    pub source: Id,
    pub target: Id,
    pub weapon: Id,
    pub origin: [f32; 3],
    pub position: [f32; 3],
    pub part: TargetPart,
    pub damage: f32,
    pub health_lost: i32,
    pub killed: bool,
}

impl Hit {
    pub fn message(&self, build: &Build, ids: &mut IdTable) -> Vec<u8> {
        let part = body_part(self.part);
        let mut frames = super::events::announce(build, ids, &[part]);
        let mut w = Writer::with_ids(ids);
        self.write(build.codec, &mut w, part);
        frames.extend(w.into_message(build.events.damage_feedback));
        frames
    }

    fn write(&self, codec: Codec, w: &mut Writer<'_>, part: Id) {
        w.id(self.source);
        for value in self.origin { w.float(value); }
        // Native packed hit flags: bit 1 is a hit, bits 3..5 hold normal/critical.
        let flags = 2 | if self.part == TargetPart::Head { 2 << 3 } else { 1 << 3 };
        w.byte(flags);
        // S2's original serializer writes the first hit flag byte twice.
        if codec == Codec::Season2 { w.byte(flags); }
        w.id(self.weapon);
        for value in self.position { w.float(value); }
        w.id(part);
        w.id(Id::NULL);
        w.id(self.target);
        w.byte(if self.killed { match codec { Codec::Season2 => 32, Codec::Season3 => 4 } } else { 0 });
        // The client negates these damage amounts into health deltas itself.
        w.int(self.health_lost);
        w.uint(1);
        w.int(0); // PHYSICAL damage component.
        w.int(0); // HEALTH_ONLY resource.
        w.float(self.damage);
        if codec == Codec::Season2 {
            w.id(Id::NULL);
            for _ in 0..3 { w.float(0.); }
        }
        w.float(0.);
        w.float(8.); // Original notification reset value.
        if codec == Codec::Season2 { w.boolean(false); }
    }
}

fn body_part(part: TargetPart) -> Id {
    match part {
        TargetPart::Head => Id { low: 0x84B8EF74504F4CAB, high: 0x00000002FC88BF3E },
        TargetPart::Body => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000312743AFF },
        TargetPart::Legs => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000656A3B7DC },
        TargetPart::UpperBody => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309333C05E887 },
        TargetPart::MiddleBody => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309340E9B0F55 },
        TargetPart::LowerBody => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309353697C83E },
        TargetPart::UpperArms => Id { low: 0x4F12F96F5E5D4C6E, high: 0x00030936C8BBB72E },
        TargetPart::LowerArms => Id { low: 0x4F12F96F5E5D4C6E, high: 0x00030937DBE93F6E },
        TargetPart::UpperLegs => Id { low: 0x4F12F96F5E5D4C6E, high: 0x000309380DDE62E1 },
        TargetPart::LowerLegs => Id { low: 0x4F12F96F5E5D4C6E, high: 0x0003093985808D5C },
        TargetPart::LeftFoot => Id { low: 0x61A7569650B62D56, high: 0x0000000AF062A6CA },
        TargetPart::RightFoot => Id { low: 0x61A7569650B62D56, high: 0x0000000B4AB75311 },
        TargetPart::LeftHand => Id { low: 0x84B8EF74504F4CAB, high: 0x000000042DCE494F },
        TargetPart::RightHand => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000505B13C96 },
        TargetPart::RightLeg => Id { low: 0x84B8EF74504F4CAB, high: 0x0000000701873472 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepted_head_hit_matches_the_original_encoder_decoder_and_validator() {
        let hit = Hit {
            source: super::super::world::LOCAL_PLAYER,
            target: Id { low: 0x10000, high: 0x100000000 },
            weapon: Id::from_guid("6ACD23B05EDFC45A000330FD32B42D10").unwrap(),
            origin: [-779.84, 26.55, 278.03], position: [-784.48, 26.65, 279.48],
            part: TargetPart::Head, damage: 29.4, health_lost: 29, killed: false,
        };
        for (codec, normal, killed) in [
            (Codec::Season2, fixture!("season2-target-damage-raw"), fixture!("season2-target-kill-raw")),
            (Codec::Season3, fixture!("season3-target-damage-raw"), fixture!("season3-target-kill-raw")),
        ] {
            let mut w = Writer::default();
            hit.write(codec, &mut w, body_part(hit.part));
            assert_eq!(w.into_bytes(), normal);
            let mut w = Writer::default();
            Hit { killed: true, ..hit }.write(codec, &mut w, body_part(hit.part));
            assert_eq!(w.into_bytes(), killed);
        }
    }
}
