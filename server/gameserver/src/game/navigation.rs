//! Walkable triangles of each match map and the Practice Zone, baked from their active Pilot navigation tiles
//! (`tools/bake_navigation.py`).

use crate::build::{Build, MatchMap};
use anyhow::{Context, ensure};
use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    path::Path,
    sync::OnceLock,
};

type Point = [f32; 3];
static MAPS: OnceLock<HashMap<(&'static str, &'static str), Navigation>> = OnceLock::new();
/// The Practice Zone's file name: its world's "Shooting Range" subnavmesh layer at the Practice profile's state.
const PRACTICE: &str = "practice";
/// Roam goals on floors this far apart stay apart.
const FLOOR_HEIGHT: f32 = 2.5;
/// A roam cell needs this much floor; slivers along walls make poor goals.
const MIN_CELL_AREA: f32 = 6.;

/// Reads `<data>/navigation/<build>/<map>.bcnav` of every match map and the Practice Zone that has one; the season's data
/// pack installs them.
pub fn load(data: &Path) -> anyhow::Result<()> {
    let mut maps = HashMap::new();
    for build in crate::build::all() {
        let keys = build.matchmaking.maps.iter().filter(|map| map.loading.is_some()).map(|map| map.key.as_str()).chain([PRACTICE]);
        for key in keys {
            let path = data.join("navigation").join(&build.name).join(format!("{key}.bcnav"));
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
            };
            maps.insert((build.name.as_str(), key), Navigation::read(&bytes).with_context(|| format!("invalid {}", path.display()))?);
        }
    }
    MAPS.set(maps).map_err(|_| anyhow::anyhow!("navigation is already loaded"))
}

pub fn for_map(build: &'static Build, map: &'static MatchMap) -> Option<&'static Navigation> {
    MAPS.get()?.get(&(build.name.as_str(), map.key.as_str()))
}

pub fn for_practice(build: &Build) -> Option<&'static Navigation> {
    MAPS.get()?.iter().find(|((name, key), _)| *name == build.name && *key == PRACTICE).map(|(_, navigation)| navigation)
}

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}
fn dot(a: Point, b: Point) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}
fn distance(a: Point, b: Point) -> f32 {
    dot(sub(a, b), sub(a, b)).sqrt()
}
fn lerp(a: Point, b: Point, t: f32) -> Point {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

struct Triangle {
    points: [Point; 3],
    centre: Point,
    /// The neighbor across the edge opposite each corner. Boundary edges stay closed.
    neighbors: [Option<usize>; 3],
}

pub struct Navigation {
    triangles: Vec<Triangle>,
}

impl Navigation {
    pub(crate) fn new(vertices: Vec<Point>, indices: Vec<[usize; 3]>) -> anyhow::Result<Self> {
        let mut triangles: Vec<_> = indices
            .iter()
            .map(|t| {
                let points = t.map(|v| vertices[v]);
                Triangle {
                    points,
                    centre: std::array::from_fn(|axis| points.iter().map(|p| p[axis]).sum::<f32>() / 3.),
                    neighbors: [None; 3],
                }
            })
            .collect();
        let mut edges: HashMap<(usize, usize), (usize, usize, bool)> = HashMap::new();
        for (index, t) in indices.iter().enumerate() {
            for corner in 0..3 {
                let (a, b) = (t[(corner + 1) % 3], t[(corner + 2) % 3]);
                let key = (a.min(b), a.max(b));
                if let Some((other, opposite, paired)) = edges.get_mut(&key) {
                    // The game's navigation has a few edges with three or four triangles (Bell Tower, Jorvik); only
                    // the first two link, the others keep that edge closed.
                    if *paired { continue; }
                    triangles[index].neighbors[corner] = Some(*other);
                    triangles[*other].neighbors[*opposite] = Some(index);
                    *paired = true;
                } else {
                    edges.insert(key, (index, corner, false));
                }
            }
        }
        Ok(Self { triangles })
    }

    /// `BCNAV1\0\0`, u32 vertex count, Y-up vertices as three f32, u32 triangle count, triangles as three u32
    /// vertex indices; all little-endian.
    fn read(bytes: &[u8]) -> anyhow::Result<Self> {
        let mut r = crate::wire::Reader::new(bytes);
        ensure!(r.bytes(8)? == b"BCNAV1\0\0", "not a BattleCat navigation file");
        let count = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
        let mut vertices = Vec::with_capacity(count.min(bytes.len() / 12));
        for _ in 0..count {
            let point = [r.f32()?, r.f32()?, r.f32()?];
            ensure!(point.iter().all(|v| v.is_finite() && v.abs() < 1_000_000.), "invalid navigation vertex");
            vertices.push(point);
        }
        let count = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
        let mut indices = Vec::with_capacity(count.min(bytes.len() / 12));
        for _ in 0..count {
            let mut triangle = [0; 3];
            for index in &mut triangle {
                *index = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
            }
            ensure!(triangle.iter().all(|&index| index < vertices.len()), "navigation vertex index out of range");
            indices.push(triangle);
        }
        r.finish()?;
        Self::new(vertices, indices)
    }

    fn weights(&self, triangle: usize, p: Point) -> Option<[f32; 3]> {
        let [a, b, c] = self.triangles[triangle].points;
        let (b, c, p) = (sub(b, a), sub(c, a), sub(p, a));
        let determinant = b[0] * c[2] - c[0] * b[2];
        if determinant.abs() < 1e-8 {
            return None;
        }
        let u = (p[0] * c[2] - c[0] * p[2]) / determinant;
        let v = (b[0] * p[2] - p[0] * b[2]) / determinant;
        Some([1. - u - v, u, v])
    }

    fn locate(&self, p: Point) -> Option<(usize, Point)> {
        self.triangles
            .iter()
            .enumerate()
            .filter_map(|(i, t)| {
                let weights = self.weights(i, p)?;
                let candidate = if weights.iter().all(|&w| w >= -1e-5) {
                    [p[0], weights.iter().zip(t.points).map(|(w, v)| w * v[1]).sum(), p[2]]
                } else {
                    (0..3)
                        .map(|j| {
                            let (a, b) = (t.points[j], t.points[(j + 1) % 3]);
                            let d = sub(b, a);
                            lerp(a, b, (dot(sub(p, a), d) / dot(d, d)).clamp(0., 1.))
                        })
                        .min_by(|a, b| distance(*a, p).total_cmp(&distance(*b, p)))?
                };
                Some((i, candidate))
            })
            .min_by(|a, b| distance(a.1, p).total_cmp(&distance(b.1, p)))
    }

    /// A straight ground trace crosses only shared triangle edges. Every height change remains
    /// a waypoint; it cannot shortcut a wall, a hole, or a different floor.
    fn trace(&self, mut triangle: usize, from: Point, to: Point) -> Option<(usize, Vec<Point>)> {
        let (mut progress, mut points) = (0., Vec::new());
        for _ in 0..self.triangles.len() {
            let end = self.weights(triangle, to)?;
            let height = |weights: [f32; 3]| weights.iter().zip(self.triangles[triangle].points).map(|(w, p)| w * p[1]).sum::<f32>();
            if end.iter().all(|&w| w >= -1e-5) {
                let y = height(end);
                if (y - to[1]).abs() > 0.05 {
                    return None;
                }
                points.push([to[0], y, to[2]]);
                return Some((triangle, points));
            }
            let start = self.weights(triangle, from)?;
            let (corner, t) = (0..3)
                .filter_map(|j| {
                    if end[j] >= -1e-5 {
                        return None;
                    }
                    let t = start[j] / (start[j] - end[j]);
                    (t >= progress - 1e-6 && t <= 1.).then_some((j, t))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1))?;
            let mut p = lerp(from, to, t);
            p[1] = height(self.weights(triangle, p)?);
            points.push(p);
            progress = progress.max(t);
            triangle = self.triangles[triangle].neighbors[corner]?;
        }
        None
    }

    /// Roam goals over the walkable area reachable from `seeds`: per `spacing` grid cell and floor with at least
    /// `MIN_CELL_AREA` of floor, the centre of the cell's largest triangle.
    pub fn spread(&self, seeds: &[Point], spacing: f32) -> Vec<Point> {
        let mut reached = vec![false; self.triangles.len()];
        let mut open: Vec<usize> = seeds.iter().filter_map(|&seed| self.locate(seed).filter(|&(_, at)| distance(at, seed) <= 2.))
            .map(|(triangle, _)| triangle).collect();
        while let Some(triangle) = open.pop() {
            if reached[triangle] { continue; }
            reached[triangle] = true;
            open.extend(self.triangles[triangle].neighbors.iter().flatten().filter(|&&next| !reached[next]));
        }
        let mut cells: HashMap<(i32, i32, i32), (f32, f32, Point)> = HashMap::new();
        for (triangle, _) in reached.iter().enumerate().filter(|(_, reached)| **reached) {
            let Triangle { points: [a, b, c], centre, .. } = self.triangles[triangle];
            let (u, v) = (sub(b, a), sub(c, a));
            let area = 0.5 * (u[0] * v[2] - u[2] * v[0]).abs();
            let key = ((centre[0] / spacing).floor() as i32, (centre[1] / FLOOR_HEIGHT).floor() as i32, (centre[2] / spacing).floor() as i32);
            let cell = cells.entry(key).or_insert((0., 0., centre));
            cell.0 += area;
            if area > cell.1 { (cell.1, cell.2) = (area, centre); }
        }
        let mut cells: Vec<_> = cells.into_iter().filter(|(_, (total, _, _))| *total >= MIN_CELL_AREA).collect();
        cells.sort_by_key(|(key, _)| *key);
        cells.into_iter().map(|(_, (_, _, centre))| centre).collect()
    }

    /// The walkable point nearest to `p`, if one lies within 2 m.
    pub fn snap(&self, p: Point) -> Option<Point> {
        self.locate(p).map(|(_, at)| at).filter(|&at| distance(at, p) <= 2.)
    }

    pub fn route(&self, from: Point, to: Point) -> Vec<Point> {
        let Some((start, origin)) = self.locate(from) else {
            return Vec::new();
        };
        if distance(origin, from) > 2. {
            return Vec::new();
        }
        let Some((goal, destination)) = self.locate(to) else {
            return Vec::new();
        };
        let heuristic = |i: usize| distance(self.triangles[i].centre, destination);
        let mut queue = BinaryHeap::from([(Reverse((heuristic(start) * 1000.) as i64), start)]);
        let mut costs = vec![f32::INFINITY; self.triangles.len()];
        costs[start] = 0.;
        let mut previous = vec![None; self.triangles.len()];
        let mut best = start;
        while let Some((_, current)) = queue.pop() {
            if heuristic(current) < heuristic(best) {
                best = current;
            }
            if current == goal {
                best = goal;
                break;
            }
            for next in self.triangles[current].neighbors.into_iter().flatten() {
                let cost = costs[current] + distance(self.triangles[current].centre, self.triangles[next].centre);
                if cost >= costs[next] {
                    continue;
                }
                costs[next] = cost;
                previous[next] = Some(current);
                queue.push((Reverse(((cost + heuristic(next)) * 1000.) as i64), next));
            }
        }
        let destination = if best == goal { destination } else { self.triangles[best].centre };
        let mut corridor = vec![best];
        while let Some(p) = previous[*corridor.last().unwrap()] {
            corridor.push(p);
        }
        corridor.reverse();
        let mut portals = Vec::new();
        for pair in corridor.windows(2) {
            let edge = self.triangles[pair[0]].neighbors.iter().position(|&n| n == Some(pair[1])).unwrap();
            let p = self.triangles[pair[0]].points;
            portals.push((pair[1], lerp(p[(edge + 1) % 3], p[(edge + 2) % 3], 0.5)));
        }
        portals.push((best, destination));
        let (mut triangle, mut at, mut index, mut path) = (start, origin, 0, Vec::new());
        if distance(origin, from) > 0.01 {
            path.push(origin);
        }
        while index < portals.len() {
            let mut chosen = None;
            for next in (index..portals.len()).rev() {
                if let Some(trace) = self.trace(triangle, at, portals[next].1) {
                    chosen = Some((next, trace));
                    break;
                }
            }
            let Some((next, (end, points))) = chosen else {
                break;
            };
            path.extend(points);
            at = portals[next].1;
            triangle = end;
            index = next + 1;
        }
        // Keep slope breaks, but remove redundant points on the same straight 3D segment.
        let mut smooth: Vec<Point> = Vec::new();
        for p in path {
            while smooth.len() >= 2 {
                let a = smooth[smooth.len() - 2];
                let b = *smooth.last().unwrap();
                let ab = distance(a, b);
                let bc = distance(b, p);
                if (ab + bc - distance(a, p)).abs() > 1e-5 {
                    break;
                }
                smooth.pop();
            }
            if smooth.last().is_none_or(|&q| distance(q, p) > 0.001) {
                smooth.push(p);
            }
        }
        smooth
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_with_a_third_triangle_links_only_the_first_two() {
        // Three triangles fan out from the edge 0-1, as stacked walkways do in the game's navigation.
        let vertices = vec![[0., 0., 0.], [1., 0., 0.], [0.5, 0., 1.], [0.5, 0., -1.], [0.5, 1., 0.5]];
        let mesh = Navigation::new(vertices, vec![[0, 1, 2], [1, 0, 3], [0, 1, 4]]).unwrap();
        assert_eq!(mesh.triangles[0].neighbors[2], Some(1));
        assert_eq!(mesh.triangles[1].neighbors[2], Some(0));
        assert_eq!(mesh.triangles[2].neighbors, [None; 3]);
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn every_baked_navigation_loads() {
        for build in ["season2", "season3"] {
            let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/navigation").join(build);
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let mesh = Navigation::read(&std::fs::read(&path).unwrap()).unwrap();
                assert!(!mesh.triangles.is_empty(), "{}", path.display());
            }
        }
    }

    fn courtyard() -> Navigation {
        let vertices: Vec<Point> = (0..4).flat_map(|z| (0..4).map(move |x| [x as f32, (x as f32 - 2.).max(0.) * 0.5, z as f32])).collect();
        let mut triangles = Vec::new();
        for z in 0..3 {
            for x in 0..3 {
                if (x, z) == (1, 1) {
                    continue;
                }
                let a = z * 4 + x;
                triangles.extend([[a, a + 1, a + 5], [a, a + 5, a + 4]]);
            }
        }
        Navigation::new(vertices, triangles).unwrap()
    }

    #[test]
    fn a_route_goes_around_a_hole_and_follows_the_ramp_height() {
        let mesh = courtyard();
        let mut at = [0.25, 0., 1.5];
        let goal = [2.75, 0.375, 1.5];
        let path = mesh.route(at, goal);
        assert!(distance(*path.last().unwrap(), goal) < 0.001, "{path:?}");
        let mut length = 0.;
        for &next in &path {
            for step in 0..=20 {
                let p = lerp(at, next, step as f32 / 20.);
                assert!(!(p[0] > 1.001 && p[0] < 1.999 && p[2] > 1.001 && p[2] < 1.999), "shortcut through hole: {p:?}");
                assert!((p[1] - (p[0] - 2.).max(0.) * 0.5).abs() < 0.001, "leaves the ground: {p:?}");
            }
            length += distance(at, next);
            at = next;
        }
        assert!(length > distance([0.25, 0., 1.5], goal) + 0.1);
    }

    #[test]
    fn a_straight_trace_cannot_jump_to_an_overlapping_upper_floor() {
        let mesh = Navigation::new(
            vec![[0., 0., 0.], [2., 0., 0.], [0., 0., 2.], [0., 3., 0.], [2., 3., 0.], [0., 3., 2.]],
            vec![[0, 1, 2], [3, 4, 5]],
        )
        .unwrap();
        assert!(mesh.trace(0, [0.25, 0., 0.25], [0.5, 3., 0.5]).is_none());
        assert!(mesh.route([0.25, 0., 0.25], [0.5, 3., 0.5]).iter().all(|p| p[1] == 0.));
    }

    #[test]
    fn a_baked_file_reads_into_connected_triangles() {
        let mut bytes = b"BCNAV1\0\0".to_vec();
        bytes.extend(4u32.to_le_bytes());
        for vertex in [[0f32, 0., 0.], [2., 0., 0.], [2., 0., 2.], [0., 0., 2.]] {
            for coordinate in vertex { bytes.extend(coordinate.to_le_bytes()); }
        }
        bytes.extend(2u32.to_le_bytes());
        for triangle in [[0u32, 1, 2], [0, 2, 3]] {
            for index in triangle { bytes.extend(index.to_le_bytes()); }
        }
        let mesh = Navigation::read(&bytes).unwrap();
        assert_eq!(mesh.triangles.len(), 2);
        assert!(mesh.triangles[0].neighbors.contains(&Some(1)), "the shared edge links both triangles");
        assert!(Navigation::read(&bytes[..bytes.len() - 1]).is_err());
        let mut outside = bytes.clone();
        *outside.last_mut().unwrap() = 1;
        assert!(Navigation::read(&outside).is_err(), "an index past the vertices");
    }

    #[test]
    #[ignore = "requires the installed Season 3 data pack"]
    fn arena_routes_on_the_authored_floor() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/navigation/season3/arena.bcnav");
        let mesh = Navigation::read(&std::fs::read(path).unwrap()).unwrap();
        for (from, to) in [([-1820.52, -6.48, 752.67], [-1779.12, -6.48, 752.15]), ([-1800., -6.39, 760.], [-1800., -6.43, 780.])] {
            let started = std::time::Instant::now();
            let path = mesh.route(from, to);
            println!("{} waypoints planned in {:?}", path.len(), started.elapsed());
            assert!(!path.is_empty());
            assert!(distance(*path.last().unwrap(), to) < 0.2, "route stopped early: {path:?}");
            let mut previous = mesh.locate(from).unwrap().1;
            for p in path {
                for i in 0..=10 {
                    let sample = lerp(previous, p, i as f32 / 10.);
                    assert!(distance(mesh.locate(sample).unwrap().1, sample) < 0.02, "off mesh: {sample:?}");
                }
                previous = p;
            }
        }
    }
}
