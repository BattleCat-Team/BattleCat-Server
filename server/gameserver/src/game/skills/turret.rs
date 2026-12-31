use crate::content::{Turret, TurretDamage};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tracking {
    target: Option<usize>,
    acquired_at: u64,
    stepped: Option<u64>,
    seen_at: Option<u64>,
    yaw: f32,
    speed: f32,
    pitch: f32,
    /// Signed yaw and pitch velocity of a braking aim, in radians per second.
    velocity: [f32; 2],
    /// xorshift state for the spread; the native generator is not reconstructed.
    rng: u64,
}

/// The same angle within ±π. A client leaves with DELTA-08 when an NPC is created with a heading outside that.
fn wrapped(angle: f32) -> f32 {
    use std::f32::consts::{PI, TAU};
    (angle + PI).rem_euclid(TAU) - PI
}

impl Tracking {
    pub fn new(yaw: f32) -> Self {
        Self { target: None, acquired_at: 0, stepped: None, seen_at: None, yaw, speed: 0., pitch: 0., velocity: [0.; 2], rng: 0x9E37_79B9_7F4A_7C15 ^ u64::from(yaw.to_bits()) }
    }

    /// Where it aims while it has a target, and for `grace_ms` after losing it.
    pub fn engaged(&self, now: u64, grace_ms: u64) -> Option<f32> {
        self.seen_at.filter(|&seen| now <= seen + grace_ms).map(|_| self.yaw)
    }

    /// The same aim drives the client's gun and the damage ray. A changed target must be acquired
    /// again; a target outside the authored firing angle cannot take damage while the gun turns.
    pub fn step(&mut self, config: Turret, target: Option<(usize, [f32; 3])>, origin: [f32; 3], now: u64)
        -> (Option<[f32; 3]>, Option<[f32; 3]>) {
        let dt = self.stepped.map_or(0., |previous| now.saturating_sub(previous) as f32 / 1000.).min(0.1);
        self.stepped = Some(now);
        let Some((conn, point)) = target else { self.target = None; self.speed = 0.; self.velocity = [0.; 2]; return (None, None); };
        self.seen_at = Some(now);
        if self.target != Some(conn) {
            self.target = Some(conn);
            self.acquired_at = now + config.acquire_ms;
            self.speed = 0.;
            self.velocity = [0.; 2];
        }
        let d: [f32; 3] = std::array::from_fn(|i| point[i] - origin[i]);
        let desired = d[0].atan2(d[2]);
        let distance = d[0].hypot(d[2]);
        let elevation = d[1].atan2(distance);
        if config.rotation_deceleration_degrees > 0. {
            let [yaw_velocity, pitch_velocity] = &mut self.velocity;
            self.yaw = wrapped(self.yaw + turn(config, yaw_velocity, wrapped(desired - self.yaw), dt));
            self.pitch += turn(config, pitch_velocity, elevation - self.pitch, dt);
        } else {
            self.speed = (self.speed + config.rotation_acceleration_degrees.to_radians() * dt).min(config.max_rotation_degrees.to_radians());
            self.yaw = wrapped(self.yaw + wrapped(desired - self.yaw).clamp(-self.speed * dt, self.speed * dt));
            self.pitch = elevation;
        }
        let height = origin[1] + distance * self.pitch.tan();
        let aim = [origin[0] + distance * self.yaw.sin(), height, origin[2] + distance * self.yaw.cos()];
        if now < self.acquired_at || wrapped(desired - self.yaw).abs() > config.firing_angle_degrees.to_radians() {
            return (Some(aim), None);
        }
        // Uniform over the spread cone's disc: the aim profiles have accuracy 100, so the spread is the only scatter.
        let radius = distance * config.spread_degrees.to_radians().tan() * self.uniform().sqrt();
        let phase = self.uniform() * std::f32::consts::TAU;
        let (horizontal, vertical) = (radius * phase.cos(), radius * phase.sin());
        let end = [aim[0] + horizontal * self.yaw.cos(), aim[1] + vertical, aim[2] - horizontal * self.yaw.sin()];
        (Some(aim), Some(end))
    }
}

/// How far a braking aim turns in `dt`: it speeds up toward the target and brakes in time to stop on it.
fn turn(config: Turret, velocity: &mut f32, error: f32, dt: f32) -> f32 {
    if dt <= 0. { return 0.; }
    let (up, down) = (config.rotation_acceleration_degrees.to_radians(), config.rotation_deceleration_degrees.to_radians());
    let wanted = (2. * down * error.abs()).sqrt().min(config.max_rotation_degrees.to_radians()).min(error.abs() / dt).copysign(error);
    let rate = if wanted * *velocity >= 0. && wanted.abs() > velocity.abs() { up } else { down };
    *velocity += (wanted - *velocity).clamp(-rate * dt, rate * dt);
    *velocity * dt
}

/// The soldier's hit box is a 0.8 x 1.8 m prism; limbs and gear fill it only partly. The turret's rounds meet a body
/// this much smaller on every side (an estimate, not an authored value).
pub const BODY_MARGIN: f32 = -0.12;

impl Tracking {
    fn uniform(&mut self) -> f32 {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        (self.rng >> 40) as f32 / (1u64 << 24) as f32
    }
}

impl Turret {
    pub fn damage_at(self, distance: f32) -> f32 {
        match self.damage {
            TurretDamage::Falloff { max, min, optimal_range, long_range } =>
                max + (min - max) * ((distance - optimal_range) / (long_range - optimal_range)).clamp(0., 1.),
            TurretDamage::Bands { damage, ranges } => ranges.iter().position(|&limit| distance <= limit).map_or(0., |band| damage[band]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Turret {
        let id = crate::wire::Id::from_guid("657B1595593EA9AC000034C46FE37752").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(id).unwrap().mechanic else { panic!("turret") };
        npc.turret.unwrap()
    }

    #[test]
    fn acquiring_and_turning_gate_damage_and_losing_a_target_clears_the_aim() {
        let c = config();
        let mut tracking = Tracking::new(0.);
        let target = Some((1, [0., 0.8, 10.]));
        for now in [0,100,200] { assert!(tracking.step(c, target, [0.,0.8,0.], now).1.is_none()); }
        assert!(tracking.step(c, target, [0.,0.8,0.], 300).1.is_some());
        let behind = Some((2, [0.,0.8,-10.]));
        for now in [400,500,600,700] { assert!(tracking.step(c, behind, [0.,0.8,0.], now).1.is_none()); }
        assert_eq!(tracking.step(c, None, [0.,0.8,0.], 800), (None,None));
        assert!(tracking.step(c, target, [0.,0.8,0.], 900).1.is_none(), "reacquiring starts a new delay");
    }

    #[test]
    fn authored_spread_misses_a_distant_soldier_and_damage_falls_off() {
        let c = config();
        assert_eq!(c.damage_at(25.), 9.);
        assert_eq!(c.damage_at(50.), 7.);
        assert_eq!(c.tick_ms, 200, "300 RPM");
        let mut tracking = Tracking::new(0.);
        let mut fired = 0;
        let mut hits = 0;
        for now in (0..20_000).step_by(100) {
            if let Some(end) = tracking.step(c, Some((1,[0.,1.,30.])), [0.,0.8,0.], now).1 {
                fired+=1;
                hits+=usize::from(super::super::ballistic::soldier([0.,0.8,0.],end,[0.,0.,30.],BODY_MARGIN).is_some());
            }
        }
        assert!(hits > 0 && hits < fired * 3 / 4, "spread must not become guaranteed direct damage");
    }

    #[test]
    fn stolas_uses_its_npc_weapon_item_bands_and_rate() {
        let id = crate::wire::Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(id).unwrap().mechanic else { panic!("Stolas") };
        let c = npc.turret.unwrap();
        // npc_weapon_player_skill018: 4/3/2 within 7/20/30 m at 550 RPM, overriding the drone weapon's 10-14 at 950.
        assert_eq!([5., 7., 15., 30., 31.].map(|d| c.damage_at(d)), [4., 4., 3., 2., 0.]);
        assert_eq!(c.tick_ms, 109);
    }

    /// The original server's Stolas landed about three of every four rounds on a slowly moving soldier at
    /// middle range (hit markers in a recording), where a perfect aim would land all of them.
    #[test]
    fn stolas_misses_a_quarter_of_its_rounds_on_a_strafing_soldier_at_middle_range() {
        let id = crate::wire::Id::from_guid("3AB3094D62EC7C86000492DBA7C3C2B2").unwrap();
        let Some(crate::content::Mechanic::DeployedNpc(npc)) = crate::content::get().ability(id).unwrap().mechanic else { panic!("Stolas") };
        let config = npc.turret.unwrap();
        let rate = |distance: f32| {
            let mut tracking = Tracking::new(0.);
            let (mut fired, mut hits, mut next) = (0, 0, 0);
            for now in (0..60_000_u64).step_by(33) {
                // Two metres to each side, turning every second.
                let strafe = 4. * ((now % 2_000) as f32 / 1_000. - 1.).abs() - 2.;
                let feet = [strafe, 0., distance];
                let end = tracking.step(config, Some((1, [feet[0], 1., feet[2]])), [0., 2., 0.], now).1;
                if let Some(end) = end.filter(|_| now >= next) {
                    next = now + config.tick_ms;
                    fired += 1;
                    hits += usize::from(super::super::ballistic::soldier([0., 2., 0.], end, feet, BODY_MARGIN).is_some());
                }
            }
            hits as f32 / fired as f32
        };
        let (near, mid, far) = (rate(6.), rate(14.), rate(25.));
        assert!(near > 0.9, "{near}");
        assert!((0.65..0.85).contains(&mid), "{mid}");
        assert!(far < 0.45, "{far}");
    }

    #[test]
    fn hit_chance_falls_with_distance_from_the_authored_spread() {
        let c = config();
        let rate = |distance: f32| {
            let mut tracking = Tracking::new(0.);
            let (mut fired, mut hits) = (0, 0);
            for now in (0..120_000).step_by(100) {
                if let Some(end) = tracking.step(c, Some((1, [0., 1., distance])), [0., 0.8, 0.], now).1 {
                    fired += 1;
                    hits += usize::from(super::super::ballistic::soldier([0., 0.8, 0.], end, [0., 0., distance], BODY_MARGIN).is_some());
                }
            }
            hits as f32 / fired as f32
        };
        let (near, mid, far) = (rate(5.), rate(15.), rate(28.));
        assert!(near > 0.95, "{near}");
        assert!(mid < near && far < mid, "{near} {mid} {far}");
        assert!((0.25..0.8).contains(&far), "{far}");
    }
}
