//! Purifier's native fire switch (S3 event 454, nested serializer 1a718f0; S2 event 453 has no direction).

use anyhow::ensure;
use crate::{build::Codec, wire::{Id, Reader}};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FireRequest {
    pub weapon: Id,
    pub firing: bool,
    /// S3's aim at the switch; otherwise the weapon actions' rays aim the flame.
    pub direction: Option<[f32; 3]>,
}

impl FireRequest {
    pub fn parse(body: &[u8], actor: Id, codec: Codec) -> anyhow::Result<Self> {
        let mut r = Reader::new(body);
        ensure!(r.raw_id()? == actor, "fire switch belongs to another player");
        let weapon = r.raw_id()?;
        let firing = r.boolean()?;
        ensure!(r.int()? == 0, "unsupported fire event index");
        let direction = if codec == Codec::Season3 {
            let direction = r.finite_vec3()?;
            let length_squared: f32 = direction.iter().map(|v| v * v).sum();
            ensure!((0.98..=1.02).contains(&length_squared), "fire direction is not normalized");
            Some(direction)
        } else { None };
        r.finish()?;
        Ok(Self { weapon, firing, direction })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Firing {
    pub direction: Option<[f32; 3]>,
    pub next_tick: u64,
    pub authorized_until: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Burning {
    /// Incendiary Rounds: the status also cancels health regeneration and ignores burn mitigation.
    pub incendiary: bool,
    pub source: usize,
    /// Passive talent or burn source ID reported on burn damage ticks.
    pub weapon: Id,
    /// Weapon that ignited the burn (reported in DeathInfo so `bc_deathscreen` shows `Loc_Incendiary` + weapon).
    pub death_weapon: Id,
    pub incarnation: u64,
    pub origin: [f32; 3],
    pub until: u64,
    pub next_tick: u64,
    pub damage: u32,
    pub tick_ms: u64,
    pub status: Option<super::UserStatus>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FirePatch {
    pub source: usize,
    pub weapon: Id,
    pub position: [f32; 3],
    pub until: u64,
    pub next_tick: u64,
    pub radius: f32,
    pub damage: u32,
    pub tick_ms: u64,
    pub burn_ms: u64,
}

impl Burning {
    /// Refresh the common Burn status without stacking damage or resetting its cadence.
    pub fn refresh(&mut self, source: usize, origin: [f32; 3], now: u64, duration_ms: u64) {
        self.source = source;
        self.origin = origin;
        self.until = now + duration_ms;
    }
}

/// The native AoE tests a cone and obstacles, without shield checks.
pub fn in_cone(origin: [f32; 3], direction: [f32; 3], target: [f32; 3], radius: f32, angle: f32) -> bool {
    let delta: [f32; 3] = std::array::from_fn(|axis| target[axis] - origin[axis]);
    let distance_squared: f32 = delta.iter().map(|v| v * v).sum();
    let along: f32 = delta.iter().zip(direction).map(|(v, d)| v * d).sum();
    distance_squared <= radius * radius && along >= 0.
        && along * along >= distance_squared * angle.to_radians().cos().powi(2)
}

/// skill_player_skill015_fp_deploy: centre, seven points at 5 m and five at 3 m.
pub fn firebomb_patches(centre: [f32; 3]) -> Vec<[f32; 3]> {
    let mut points = vec![centre];
    for (count, radius) in [(7, 5.), (5, 3.)] {
        points.extend((0..count).map(|index| {
            let angle = std::f32::consts::TAU * index as f32 / count as f32;
            [centre[0] + radius * angle.cos(), centre[1], centre[2] + radius * angle.sin()]
        }));
    }
    points
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_native_fire_switches_validate_the_actor_weapon_index_and_direction() {
        let actor = crate::game::world::LOCAL_PLAYER;
        for (build, bytes, firing) in [
            (crate::build::season3(), fixture!("season3-purifier-fire-start"), true), (crate::build::season3(), fixture!("season3-purifier-fire-stop"), false),
            (crate::build::season2(), fixture!("season2-purifier-fire-start"), true), (crate::build::season2(), fixture!("season2-purifier-fire-stop"), false),
        ] {
            let message = crate::wire::Message::parse(&bytes).unwrap();
            assert_eq!(message.opcode, build.events.continuous_fire.unwrap());
            let request = FireRequest::parse(&message.body, actor, build.codec).unwrap();
            assert_eq!(request.weapon.to_guid(), "EBE060C25ED6282300033CB8C360A908");
            assert_eq!(request.firing, firing);
            assert_eq!(request.direction.is_some(), build.codec == Codec::Season3);
            assert!(FireRequest::parse(&message.body, Id::NULL, build.codec).is_err());
            for length in 0..message.body.len() {
                assert!(FireRequest::parse(&message.body[..length], actor, build.codec).is_err());
            }
            if build.codec == Codec::Season3 {
                let mut malformed = message.body.clone();
                let len = malformed.len();
                malformed[len - 12..].fill(0);
                assert!(FireRequest::parse(&malformed, actor, build.codec).is_err());
            }
        }
    }

    #[test]
    fn flame_cone_rejects_range_side_and_behind() {
        let hit = |at| in_cone([0.; 3], [0., 0., 1.], at, 12., 10.);
        assert!(hit([0., 0., 12.]));
        assert!(!hit([0., 0., 12.01]));
        assert!(!hit([0., 0., -1.]));
        assert!(hit([1., 0., 10.]));
        assert!(!hit([2., 0., 10.]));
    }

    #[test]
    fn firebomb_keeps_authored_patch_gaps_and_blast_falloff() {
        let points = firebomb_patches([0.; 3]);
        assert_eq!(points.len(), 13);
        let gap = [6. * (std::f32::consts::PI / 7.).cos(), 0., 6. * (std::f32::consts::PI / 7.).sin()];
        assert!(points.iter().all(|point| point.iter().zip(gap).map(|(a, b)| (a - b).powi(2)).sum::<f32>() > 4.));
        let blast = crate::content::Blast { min_damage: 33., max_damage: 100., min_radius: 1., max_radius: 7., falloff: None };
        assert_eq!(blast.damage(0.), 100.);
        assert_eq!(blast.damage(1.), 100.);
        assert_eq!(blast.damage(4.), 66.5);
        assert_eq!(blast.damage(7.), 33.);
        assert_eq!(blast.damage(7.01), 0.);
    }
}
