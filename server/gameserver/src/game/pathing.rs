//! Ground paths for server-driven NPCs over the baked map collision.
//!
//! The collision holds sight- and shot-blocking triangles only, no walkable surface, so the
//! planner assumes the NPC stays on the level of its start and treats a cell step as blocked when
//! a surface lies across it at knee or chest height. Without collision data (Practice) the path is
//! the straight line.

use std::{cmp::Reverse, collections::{BinaryHeap, HashMap}};

use super::collision::{Collision, Query};

type Vec3 = [f32; 3];

/// Grid pitch in meters. The bot is 0.4 m wide, so cells this size keep it off walls.
const CELL: f32 = 0.5;
/// A search stays inside this many cells of the start-goal midpoint, and expands at most `LIMIT` of them.
const RADIUS_CELLS: i32 = 80;
const LIMIT: usize = 6000;
/// Heights of the swept segments above the NPC's feet.
const LEVELS: [f32; 2] = [0.3, 0.9];
/// The NPC's agent radius (0.4 m), rounded down.
const MARGIN: f32 = 0.3;

/// Whether the NPC can walk the straight line between two points.
pub fn clear(collision: &Collision, from: Vec3, to: Vec3) -> bool {
    // The sweep reaches past both ends and to both sides by the NPC's radius, so it keeps off wall
    // ends and a surface right at a cell is not skipped.
    let d = [to[0] - from[0], to[2] - from[2]];
    let length = d[0].hypot(d[1]);
    let (along, side) = if length > 1e-4 { ([d[0] / length, d[1] / length], [-d[1] / length, d[0] / length]) } else { ([0.; 2], [0.; 2]) };
    LEVELS.iter().all(|&height| [-1., 0., 1.].iter().all(|&lateral| {
        let shift = |p: Vec3, sign: f32| [p[0] + sign * along[0] * MARGIN + lateral * side[0] * MARGIN, p[1] + height,
            p[2] + sign * along[1] * MARGIN + lateral * side[1] * MARGIN];
        let (a, b) = (shift(from, -1.), shift(to, 1.));
        !collision.blocked(a, b, Query::Sight) && !collision.blocked(a, b, Query::Shot)
    }))
}

/// Waypoints from `from` to `to`, without `from` and ending at `to`. A goal that cannot be reached
/// ends the path at the explored cell nearest to it.
pub fn route(collision: Option<&Collision>, from: Vec3, mut to: Vec3) -> Vec<Vec3> {
    to[1] = from[1];
    let Some(collision) = collision else { return vec![to] };
    if clear(collision, from, to) { return vec![to]; }
    let cell_of = |p: Vec3| ((p[0] / CELL).round() as i32, (p[2] / CELL).round() as i32);
    let point = |c: (i32, i32)| [c.0 as f32 * CELL, from[1], c.1 as f32 * CELL];
    let (start, goal) = (cell_of(from), cell_of(to));
    let centre = ((start.0 + goal.0) / 2, (start.1 + goal.1) / 2);
    let heuristic = |c: (i32, i32)| (((c.0 - goal.0).pow(2) + (c.1 - goal.1).pow(2)) as f32).sqrt();
    let mut open = BinaryHeap::new();
    let mut cost: HashMap<(i32, i32), f32> = HashMap::from([(start, 0.)]);
    let mut came: HashMap<(i32, i32), (i32, i32)> = HashMap::new();
    let key = |f: f32| Reverse((f * 1000.) as i64);
    open.push((key(heuristic(start)), start));
    let (mut best, mut best_h) = (start, heuristic(start));
    let mut expanded = 0;
    while let Some((_, current)) = open.pop() {
        if current == goal { best = goal; break; }
        expanded += 1;
        if expanded > LIMIT { break; }
        let h = heuristic(current);
        if h < best_h { best = current; best_h = h; }
        let so_far = cost[&current];
        for (dx, dz) in [(1, 0), (-1, 0), (0, 1), (0, -1), (1, 1), (1, -1), (-1, 1), (-1, -1)] {
            let next = (current.0 + dx, current.1 + dz);
            if (next.0 - centre.0).abs() > RADIUS_CELLS || (next.1 - centre.1).abs() > RADIUS_CELLS { continue; }
            let step = if dx != 0 && dz != 0 { std::f32::consts::SQRT_2 } else { 1. };
            let total = so_far + step;
            if cost.get(&next).is_some_and(|&known| known <= total) { continue; }
            // A diagonal also needs both of its sides open, so the NPC does not clip a corner.
            let open_step = clear(collision, point(current), point(next))
                && (dx == 0 || dz == 0 || (clear(collision, point(current), point((current.0 + dx, current.1)))
                    && clear(collision, point(current), point((current.0, current.1 + dz)))));
            if !open_step { continue; }
            cost.insert(next, total);
            came.insert(next, current);
            open.push((key(total + heuristic(next)), next));
        }
    }
    let mut cells = vec![best];
    while let Some(&previous) = came.get(cells.last().expect("non-empty")) { cells.push(previous); }
    cells.reverse();
    let mut points: Vec<Vec3> = cells.into_iter().skip(1).map(point).collect();
    if best == goal { points.push(to); }
    // String pulling: skip every waypoint a later one can be reached from directly.
    let mut path = Vec::new();
    let mut anchor = from;
    let mut index = 0;
    while index < points.len() {
        let mut far = index;
        for candidate in (index + 1..points.len()).rev() {
            if clear(collision, anchor, points[candidate]) { far = candidate; break; }
        }
        anchor = points[far];
        path.push(anchor);
        index = far + 1;
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wall across x = 5 from z = -4 to z = 4, 3 m high.
    fn wall() -> Collision {
        let quad = |a: Vec3, b: Vec3, c: Vec3, d: Vec3| {
            let blocks = super::super::collision::Blocks { sight: true, shots: true };
            [([a, b, c], blocks), ([a, c, d], blocks)]
        };
        Collision::new(quad([5., 0., -4.], [5., 3., -4.], [5., 3., 4.], [5., 0., 4.]))
    }

    #[test]
    fn without_collision_or_obstacles_the_path_is_the_straight_line() {
        assert_eq!(route(None, [0.; 3], [10., 0., 0.]), [[10., 0., 0.]]);
        assert_eq!(route(Some(&wall()), [0.; 3], [-10., 0., 0.]), [[-10., 0., 0.]]);
    }

    #[test]
    fn a_wall_is_walked_around_and_the_path_reaches_the_goal() {
        let collision = wall();
        let path = route(Some(&collision), [0., 0., 0.], [10., 0., 0.]);
        assert_eq!(path.last(), Some(&[10., 0., 0.]));
        assert!(path.len() >= 2, "a detour has a corner: {path:?}");
        let mut from = [0., 0., 0.];
        for &to in &path {
            assert!(clear(&collision, from, to), "every leg is open: {from:?} -> {to:?}");
            from = to;
        }
        assert!(path.iter().all(|p| p[0] != 5. || p[2].abs() > 4.), "no waypoint sits in the wall: {path:?}");
        assert!(path.iter().any(|p| p[2].abs() >= 4.3), "it passes the wall's end with room: {path:?}");
    }

    #[test]
    fn an_enclosed_bot_does_not_fall_back_to_walking_through_a_wall() {
        let blocks = super::super::collision::Blocks { sight: true, shots: true };
        let mut triangles = Vec::new();
        for (a, b) in [([-1., 0., -1.], [1., 0., -1.]), ([1., 0., -1.], [1., 0., 1.]),
            ([1., 0., 1.], [-1., 0., 1.]), ([-1., 0., 1.], [-1., 0., -1.])] {
            let c = [b[0], 3., b[2]];
            let d = [a[0], 3., a[2]];
            triangles.extend([([a, b, c], blocks), ([a, c, d], blocks)]);
        }
        let collision = Collision::new(triangles);
        let mut from = [0.; 3];
        for to in route(Some(&collision), from, [10., 0., 0.]) {
            assert!(clear(&collision, from, to), "a partial route must also avoid walls");
            from = to;
        }
        assert!(from[0] < 1., "the bot stays inside the enclosure");
    }

    #[test]
    fn following_a_jumping_player_keeps_the_route_on_the_bots_level() {
        assert_eq!(route(None, [0., 2., 0.], [10., 5., 0.]), [[10., 2., 0.]]);
    }
}
