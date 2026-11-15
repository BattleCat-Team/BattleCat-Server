//! GS-Kommando's Active Defense System (`skill017`): 7 m sphere interception of hostile
//! thrown gadgets, thrown skill devices, and ballistic blast projectiles.

use crate::game::collision::{Collision, Query};
use crate::wire::Id;

/// `CatcherVolumeModifier` node ID in `skill_player_skill017_deploy`.
pub const CATCHER_NODE: i32 = 47625;

/// Vertical height above the ADS ground pivot from which interception zap & LoS check originate.
pub const ADS_EMITTER_HEIGHT: f32 = 0.15;

/// Linearly interpolates a projectile segment traversed between `prev_now` and `now`.
pub fn flight_segment(origin: [f32; 3], end: [f32; 3], start_ms: u64, end_ms: u64, prev_now: u64, now: u64) -> ([f32; 3], [f32; 3]) {
    if end_ms <= start_ms {
        return (end, end);
    }
    let span = (end_ms - start_ms) as f32;
    let t0 = (prev_now.clamp(start_ms, end_ms) - start_ms) as f32 / span;
    let t1 = (now.clamp(start_ms, end_ms) - start_ms) as f32 / span;
    let lerp = |t: f32| std::array::from_fn(|axis| origin[axis] + (end[axis] - origin[axis]) * t);
    (lerp(t0), lerp(t1))
}

/// First point on segment `a -> b` inside the sphere `(center, radius)`, if the segment enters it.
pub fn segment_hits_sphere(a: [f32; 3], b: [f32; 3], center: [f32; 3], radius: f32) -> Option<[f32; 3]> {
    let m: [f32; 3] = std::array::from_fn(|i| a[i] - center[i]);
    let r2 = radius * radius;
    let m2 = m.iter().map(|v| v * v).sum::<f32>();
    if m2 <= r2 {
        return Some(a);
    }
    let d: [f32; 3] = std::array::from_fn(|i| b[i] - a[i]);
    let d2 = d.iter().map(|v| v * v).sum::<f32>();
    if d2 <= 1e-12 {
        return None;
    }
    let md = (0..3).map(|i| m[i] * d[i]).sum::<f32>();
    if md >= 0. {
        return None;
    }
    let disc = md * md - d2 * (m2 - r2);
    if disc < 0. {
        return None;
    }
    let t = (-md - disc.sqrt()) / d2;
    if !(0. ..=1.).contains(&t) {
        return None;
    }
    Some(std::array::from_fn(|i| a[i] + d[i] * t))
}

/// Returns the interception point if an active ADS at `ads_pos` with `radius` can see and catch
/// a projectile traversing `seg_a -> seg_b`.
pub fn can_intercept(ads_pos: [f32; 3], radius: f32, seg_a: [f32; 3], seg_b: [f32; 3], collision: Option<&Collision>) -> Option<[f32; 3]> {
    let hit = segment_hits_sphere(seg_a, seg_b, ads_pos, radius)?;
    let emitter = [ads_pos[0], ads_pos[1] + ADS_EMITTER_HEIGHT, ads_pos[2]];
    if collision.is_some_and(|map| map.blocked(emitter, hit, Query::Sight)) {
        return None;
    }
    Some(hit)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CatchEvent {
    pub ads_owner: usize,
    pub ads_instance: Id,
    pub target_owner: usize,
    pub position: [f32; 3],
    pub throw_id: u8,
    pub projectile: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::collision::Blocks;

    #[test]
    fn segment_intersection_finds_entry_inside_and_misses_outside() {
        let center = [0., 0., 0.];
        assert_eq!(segment_hits_sphere([0., 0., 0.], [5., 0., 0.], center, 7.), Some([0., 0., 0.]));
        let hit = segment_hits_sphere([-12., 0., 0.], [12., 0., 0.], center, 7.).unwrap();
        assert!((hit[0] - (-7.)).abs() < 1e-4 && hit[1] == 0. && hit[2] == 0.);
        assert_eq!(segment_hits_sphere([-12., 8., 0.], [12., 8., 0.], center, 7.), None);
        assert_eq!(segment_hits_sphere([-12., 0., 0.], [-8., 0., 0.], center, 7.), None);
    }

    #[test]
    fn line_of_sight_wall_blocks_interception() {
        let wall = Collision::new([
            ([[3., -5., -5.], [3., 5., -5.], [3., 5., 5.]], Blocks { sight: true, shots: true }),
            ([[3., -5., -5.], [3., 5., 5.], [3., -5., 5.]], Blocks { sight: true, shots: true }),
        ]);
        assert_eq!(can_intercept([0., 0., 0.], 7., [5., 1., 0.], [6., 1., 0.], Some(&wall)), None);
        assert!(can_intercept([0., 0., 0.], 7., [1., 1., 0.], [2., 1., 0.], Some(&wall)).is_some());
    }

    #[test]
    fn flight_interpolation_slices_tick_progress() {
        let (a, b) = flight_segment([0., 0., 0.], [10., 0., 0.], 1000, 2000, 1200, 1400);
        assert!((a[0] - 2.).abs() < 1e-4 && (b[0] - 4.).abs() < 1e-4);
    }
}
