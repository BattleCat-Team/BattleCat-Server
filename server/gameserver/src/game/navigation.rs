//! Walkable triangles of each match map and the Practice Zone, baked from their active Pilot navigation tiles
//! (`tools/bake_navigation.py`).

use crate::build::{Build, MatchMap};
use anyhow::{Context, ensure};
use std::{
    cell::RefCell,
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    path::Path,
    sync::OnceLock,
};

struct SearchScratch {
    stamp: u32,
    seen: Vec<u32>,
    closed: Vec<u32>,
    costs: Vec<f32>,
    previous: Vec<Option<(usize, Step)>>,
    queue: BinaryHeap<(Reverse<i64>, usize)>,
}

impl SearchScratch {
    fn new() -> Self {
        Self { stamp: 0, seen: Vec::new(), closed: Vec::new(), costs: Vec::new(), previous: Vec::new(), queue: BinaryHeap::new() }
    }

    fn reset(&mut self, len: usize) -> u32 {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.seen.fill(0);
            self.closed.fill(0);
            self.stamp = 1;
        }
        if self.seen.len() < len {
            self.seen.resize(len, 0);
            self.closed.resize(len, 0);
            self.costs.resize(len, f32::INFINITY);
            self.previous.resize(len, None);
        }
        self.queue.clear();
        self.stamp
    }
}

thread_local! {
    static SEARCH_SCRATCH: RefCell<SearchScratch> = RefCell::new(SearchScratch::new());
}

type Point = [f32; 3];
static MAPS: OnceLock<HashMap<(&'static str, &'static str), Navigation>> = OnceLock::new();
/// The Practice Zone's file name: its world's "Shooting Range" subnavmesh layer at the Practice profile's state.
const PRACTICE: &str = "practice";
/// The edges of the floor on both sides of the Abilities & Ultras entrance. The navigation was built with the area
/// closed, so it has a gap where the wall stood.
const ABILITY_AREA_ENTRANCE: [[Point; 2]; 2] = [
    [[-751.88, 25.02, 272.], [-748.68, 25.02, 272.]],
    [[-751.84, 25.02, 272.96], [-748.76, 25.02, 272.88]],
];
/// Roam goals on floors this far apart stay apart.
const FLOOR_HEIGHT: f32 = 2.5;
/// A roam cell needs this much floor; slivers along walls make poor goals.
const MIN_CELL_AREA: f32 = 6.;
/// The largest spawn room is 564 m2 (Jorvik); the smallest piece of playable ground is far larger.
const MIN_GROUND_AREA: f32 = 1000.;
/// The navigation keeps its agent radius from walls, so a wall's foot and top edges lie 0.3 to 0.45 m apart
/// across; players mantle 1.26 to 2.12 m and drop from higher.
const LEDGE_GAP: std::ops::RangeInclusive<f32> = 0.25..=0.55;
const MIN_RISE: f32 = 1.;
/// Only climb genuine elevation changes (>= 1 m) rather than low waist-high cover/railings.
const MIN_LINK_RISE: f32 = 1.0;
pub const MAX_CLIMB: f32 = 2.15;
/// How far a link's edge centre may lie from the floor it starts or ends on.
const LINK_SNAP: f32 = 0.3;
const MAX_DROP: f32 = 4.;
/// A ledge's edges must overlap this far to fit a soldier.
const MIN_LEDGE_WIDTH: f32 = 0.4;
/// Route costs of crossing a ledge on top of its distance, in metres.
const CLIMB_COST: f32 = 9.;
const CLIMB_RISE_WEIGHT: f32 = 2.;
/// How far inside its edge a route walks to a ledge, and how close it must get to mantle or drop there.
const LEDGE_INSET: f32 = 0.05;
const LEDGE_REACH: f32 = 0.2;
const DROP_COST: f32 = 1.;

/// Reads `<data>/navigation/<build>/<map>.bcnav` of every match map and the Practice Zone that has one; the season's data
/// pack installs them.
pub fn load(data: &Path) -> anyhow::Result<()> {
    let mut maps = HashMap::new();
    for build in crate::build::all() {
        let mut entries: Vec<_> = build.matchmaking.maps.iter()
            .filter_map(|map| map.loading.as_ref().map(|loading| (map.key.as_str(), Some(loading))))
            .collect();
        entries.push((PRACTICE, None));
        for (key, loading) in entries {
            let path = data.join("navigation").join(&build.name).join(format!("{key}.bcnav"));
            let bytes = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).with_context(|| format!("cannot read {}", path.display())),
            };
            let mut navigation = Navigation::read_filtered(&bytes, loading).with_context(|| format!("invalid {}", path.display()))?;
            if key == PRACTICE { navigation.bridge(ABILITY_AREA_ENTRANCE); }
            maps.insert((build.name.as_str(), key), navigation);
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

/// Spatial grid cell size (metres) for fast nearest-triangle lookup.
const GRID_CELL: f32 = 4.;

fn grid_cell(p: Point) -> (i32, i32) {
    ((p[0] / GRID_CELL).floor() as i32, (p[2] / GRID_CELL).floor() as i32)
}

fn distance_sq(a: Point, b: Point) -> f32 {
    let d = sub(a, b);
    dot(d, d)
}

pub struct Navigation {
    triangles: Vec<Triangle>,
    links: Vec<Link>,
    grid: HashMap<(i32, i32), Vec<usize>>,
}

/// One of the game's navigation links, the only places clients mantle: the foot edge they stand at and the top
/// edge they grip, as a client's mantle reports them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Link {
    pub foot: [Point; 2],
    pub top: [Point; 2],
}

/// A wall soldiers drop down or, over one of the game's links, mantle up: the navigation's boundary edge at its
/// foot and the one on its top, trimmed to where they face each other, or the link's own edges, with the
/// triangles they bound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ledge {
    pub foot: [Point; 2],
    pub top: [Point; 2],
    pub link: Option<Link>,
    lower: usize,
    upper: usize,
}

impl Ledge {
    pub fn foot_centre(&self) -> Point {
        lerp(self.foot[0], self.foot[1], 0.5)
    }
    pub fn top_centre(&self) -> Point {
        lerp(self.top[0], self.top[1], 0.5)
    }
    pub fn rise(&self) -> f32 {
        self.top_centre()[1] - self.foot_centre()[1]
    }
    /// The horizontal unit direction from the foot to the top.
    pub fn inward(&self) -> Point {
        let to = sub(self.top_centre(), self.foot_centre());
        let length = to[0].hypot(to[2]).max(1e-6);
        [to[0] / length, 0., to[2] / length]
    }
    fn climbable(&self) -> bool {
        self.link.is_some()
    }
}

/// A map's ledges and, per triangle, the ledges at its edges.
#[derive(Default)]
pub struct Ledges {
    pub list: Vec<Ledge>,
    exits: HashMap<usize, Vec<usize>>,
}

/// One part of a route over ledges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Leg {
    Walk(Point),
    Climb(Ledge),
    Drop(Ledge),
}

impl Leg {
    pub fn end(&self) -> Point {
        match self {
            Leg::Walk(point) => *point,
            Leg::Climb(ledge) => ledge.top_centre(),
            Leg::Drop(ledge) => ledge.foot_centre(),
        }
    }
}

/// How a corridor enters a triangle: across a shared edge, or over a ledge up or down.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Step {
    Edge,
    Ledge(usize, bool),
}

impl Navigation {
    pub(crate) fn new(vertices: Vec<Point>, indices: Vec<[usize; 3]>, links: Vec<Link>) -> anyhow::Result<Self> {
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
        let mut navigation = Self { triangles, links, grid: HashMap::new() };
        for index in 0..navigation.triangles.len() { navigation.enter_grid(index); }
        Ok(navigation)
    }

    fn enter_grid(&mut self, index: usize) {
        let points = self.triangles[index].points;
        let lo = grid_cell(std::array::from_fn(|axis| points.iter().map(|p| p[axis]).fold(f32::INFINITY, f32::min)));
        let hi = grid_cell(std::array::from_fn(|axis| points.iter().map(|p| p[axis]).fold(f32::NEG_INFINITY, f32::max)));
        for x in lo.0..=hi.0 {
            for z in lo.1..=hi.1 {
                self.grid.entry((x, z)).or_default().push(index);
            }
        }
    }

    /// The triangle with this boundary edge, and the corner opposite it.
    fn boundary(&self, edge: [Point; 2]) -> Option<(usize, usize)> {
        let same = |a: Point, b: Point| distance_sq(a, b) < 1e-4;
        self.triangles.iter().enumerate().find_map(|(index, triangle)| {
            (0..3).find(|&corner| {
                let (a, b) = (triangle.points[(corner + 1) % 3], triangle.points[(corner + 2) % 3]);
                triangle.neighbors[corner].is_none() && (same(a, edge[0]) && same(b, edge[1]) || same(a, edge[1]) && same(b, edge[0]))
            }).map(|corner| (index, corner))
        })
    }

    /// Joins two boundary edges, given in the same direction, with floor. Returns whether the navigation has both.
    fn bridge(&mut self, [near, far]: [[Point; 2]; 2]) -> bool {
        let (Some(from), Some(to)) = (self.boundary(near), self.boundary(far)) else { return false };
        let first = self.triangles.len();
        let floor = |points: [Point; 3], neighbors| Triangle {
            points,
            centre: std::array::from_fn(|axis| points.iter().map(|p| p[axis]).sum::<f32>() / 3.),
            neighbors,
        };
        self.triangles.push(floor([near[0], near[1], far[1]], [None, Some(first + 1), Some(from.0)]));
        self.triangles.push(floor([near[0], far[1], far[0]], [Some(to.0), None, Some(first)]));
        self.triangles[from.0].neighbors[from.1] = Some(first);
        self.triangles[to.0].neighbors[to.1] = Some(first + 1);
        self.enter_grid(first);
        self.enter_grid(first + 1);
        true
    }

    #[cfg(test)]
    fn read(bytes: &[u8]) -> anyhow::Result<Self> {
        Self::read_filtered(bytes, None)
    }

    /// `BCNAV2\0\0`, u32 vertex count, Y-up vertices as three f32, u32 triangle count, triangles as three u32
    /// vertex indices, u32 link count, links as foot and top edges of two Y-up points each; all little-endian.
    /// Leaves out the floor in the map's kill and damage volumes.
    fn read_filtered(bytes: &[u8], loading: Option<&crate::build::MapLoading>) -> anyhow::Result<Self> {
        let mut r = crate::wire::Reader::new(bytes);
        ensure!(r.bytes(8)? == b"BCNAV2\0\0", "not a BattleCat navigation file");
        let point = |r: &mut crate::wire::Reader| -> anyhow::Result<Point> {
            let point = [r.f32()?, r.f32()?, r.f32()?];
            ensure!(point.iter().all(|v| v.is_finite() && v.abs() < 1_000_000.), "invalid navigation point");
            Ok(point)
        };
        let count = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
        let mut vertices = Vec::with_capacity(count.min(bytes.len() / 12));
        for _ in 0..count {
            vertices.push(point(&mut r)?);
        }
        let count = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
        let mut indices = Vec::with_capacity(count.min(bytes.len() / 12));
        for _ in 0..count {
            let mut triangle = [0; 3];
            for index in &mut triangle {
                *index = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
            }
            ensure!(triangle.iter().all(|&index| index < vertices.len()), "navigation vertex index out of range");
            if let Some(loading) = loading {
                let pts = triangle.map(|v| vertices[v]);
                let centre = std::array::from_fn(|axis| (pts[0][axis] + pts[1][axis] + pts[2][axis]) / 3.);
                let lethal = |p: Point| loading.kill_volumes.iter().any(|rows| super::zone_control::inside_box(rows, p))
                    || loading.damage_volumes.iter().flat_map(|damage| &damage.volumes)
                        .any(|v| super::zone_control::inside_volume(&v.polygon, v.floor, v.height, p));
                if lethal(centre) || pts.iter().any(|&p| lethal(p)) {
                    continue;
                }
            }
            indices.push(triangle);
        }
        let count = u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize;
        let mut links = Vec::with_capacity(count.min(bytes.len() / 48));
        for _ in 0..count {
            links.push(Link { foot: [point(&mut r)?, point(&mut r)?], top: [point(&mut r)?, point(&mut r)?] });
        }
        r.finish()?;
        Self::new(vertices, indices, links)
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

    fn locate_nearby(&self, p: Point) -> Option<(usize, Point)> {
        let (cx, cz) = grid_cell(p);
        let mut best: Option<(usize, Point, f32)> = None;
        for dx in -1..=1 {
            for dz in -1..=1 {
                let Some(bucket) = self.grid.get(&(cx + dx, cz + dz)) else { continue };
                if let Some((i, at)) = self.nearest(bucket.iter().copied(), p) {
                    let d2 = distance_sq(at, p);
                    if best.is_none_or(|(_, _, bd2)| d2 < bd2) {
                        best = Some((i, at, d2));
                    }
                }
            }
        }
        best.map(|(i, at, _)| (i, at))
    }

    /// The highest floor below `p`, up to a step above it. The navigation keeps its agent radius from walls and props,
    /// so where it has no floor right below, the closest one within a metre across counts.
    pub fn floor_below(&self, p: Point) -> Option<Point> {
        const STEP: f32 = 0.5;
        const REACH: f32 = 1.;
        let (cx, cz) = grid_cell(p);
        let nearby = (-1..=1).flat_map(|dx| (-1..=1).map(move |dz| (cx + dx, cz + dz)))
            .filter_map(|cell| self.grid.get(&cell)).flatten().copied();
        let across = |at: Point| (at[0] - p[0]).hypot(at[2] - p[2]);
        nearby.filter_map(|triangle| {
                // Measured at the triangle's own height, so that only the distance across decides its closest point.
                let level = [p[0], self.triangles[triangle].centre[1], p[2]];
                self.nearest(std::iter::once(triangle), level).map(|(_, at)| at)
            })
            .filter(|&at| at[1] <= p[1] + STEP && across(at) <= REACH)
            .min_by(|&a, &b| across(a).total_cmp(&across(b)).then(b[1].total_cmp(&a[1])))
            .map(|at| [p[0], at[1], p[2]])
    }

    fn locate(&self, p: Point) -> Option<(usize, Point)> {
        if let Some((i, at)) = self.locate_nearby(p) && distance_sq(at, p) <= GRID_CELL * GRID_CELL {
            return Some((i, at));
        }
        self.nearest(0..self.triangles.len(), p)
    }

    /// The point of `candidates` nearest to `p`, with its triangle.
    fn nearest(&self, candidates: impl Iterator<Item = usize>, p: Point) -> Option<(usize, Point)> {
        candidates
            .map(|i| (i, &self.triangles[i]))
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
                        .min_by(|a, b| distance_sq(*a, p).total_cmp(&distance_sq(*b, p)))?
                };
                Some((i, candidate, distance_sq(candidate, p)))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2))
            .map(|(i, at, _)| (i, at))
    }

    /// A straight ground trace crosses only shared triangle edges. Every height change remains
    /// a waypoint; it cannot shortcut a wall, a hole, or a different floor.
    fn trace(&self, mut triangle: usize, from: Point, to: Point) -> Option<(usize, Vec<Point>)> {
        let (mut progress, mut points) = (0., Vec::new());
        for _ in 0..self.triangles.len().min(256) {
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
                    // A start on the edge (a portal the previous trace ended on) can round to just outside it.
                    let inside = start[j].max(0.);
                    let t = inside / (inside - end[j]);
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

    /// Roam goals over the walkable area reachable from `seeds`, also over `ledges`: per `spacing` grid cell and
    /// floor with at least `MIN_CELL_AREA` of floor, the centre of the cell's largest triangle.
    #[cfg(test)]
    pub fn spread(&self, seeds: &[Point], spacing: f32, ledges: &Ledges) -> Vec<Point> {
        self.goals(&self.flood(seeds, ledges, &|_, _| false), spacing)
    }

    /// `spread` without spawn rooms: pieces of ground under `MIN_GROUND_AREA` that `solid` doors cut off. The mesh runs
    /// through those doors, but they open only to the team, and in the stage, that spawns behind them.
    pub fn ground_spread(&self, seeds: &[Point], spacing: f32, ledges: &Ledges, solid: &dyn Fn(Point, Point) -> bool) -> Vec<Point> {
        let mut reached = self.flood(seeds, ledges, &|_, _| false);
        let mut seen = vec![false; self.triangles.len()];
        for start in 0..self.triangles.len() {
            if seen[start] || !reached[start] { continue; }
            seen[start] = true;
            let (mut piece, mut next, mut area) = (vec![start], 0, 0.);
            while let Some(&index) = piece.get(next) {
                next += 1;
                area += self.area(index);
                let ledges = ledges.exits.get(&index).into_iter().flatten().map(|&exit| ledges.list[exit])
                    .map(|ledge| if ledge.lower == index { ledge.upper } else { ledge.lower });
                let open = (0..3).filter_map(|corner| self.passage(index, corner, solid)).chain(ledges);
                for other in open {
                    if reached[other] && !std::mem::replace(&mut seen[other], true) { piece.push(other); }
                }
            }
            if area < MIN_GROUND_AREA { for index in piece { reached[index] = false; } }
        }
        self.goals(&reached, spacing)
    }

    fn area(&self, triangle: usize) -> f32 {
        let [a, b, c] = self.triangles[triangle].points;
        let (u, v) = (sub(b, a), sub(c, a));
        0.5 * (u[0] * v[2] - u[2] * v[0]).abs()
    }

    /// The neighbour across an edge a body fits through: some point of it is free of `solid` from both centres, at
    /// waist or chest height.
    fn passage(&self, index: usize, corner: usize, solid: &dyn Fn(Point, Point) -> bool) -> Option<usize> {
        let triangle = &self.triangles[index];
        let next = triangle.neighbors[corner]?;
        let free = |a: Point, b: Point| [0.7, 1.3].iter().any(|&height| {
            let raise = |p: Point| [p[0], p[1] + height, p[2]];
            !solid(raise(a), raise(b))
        });
        let (a, b) = (triangle.points[(corner + 1) % 3], triangle.points[(corner + 2) % 3]);
        [0.5, 0.2, 0.8].iter().any(|&t| {
            let gate = lerp(a, b, t);
            free(triangle.centre, gate) && free(gate, self.triangles[next].centre)
        }).then_some(next)
    }

    fn goals(&self, reached: &[bool], spacing: f32) -> Vec<Point> {
        let mut cells: HashMap<(i32, i32, i32), (f32, f32, Point)> = HashMap::new();
        for (triangle, _) in reached.iter().enumerate().filter(|(_, reached)| **reached) {
            let (centre, area) = (self.triangles[triangle].centre, self.area(triangle));
            let key = ((centre[0] / spacing).floor() as i32, (centre[1] / FLOOR_HEIGHT).floor() as i32, (centre[2] / spacing).floor() as i32);
            let cell = cells.entry(key).or_insert((0., 0., centre));
            cell.0 += area;
            if area > cell.1 { (cell.1, cell.2) = (area, centre); }
        }
        let mut cells: Vec<_> = cells.into_iter().filter(|(_, (total, _, _))| *total >= MIN_CELL_AREA).collect();
        cells.sort_by_key(|(key, _)| *key);
        cells.into_iter().map(|(_, (_, _, centre))| centre).collect()
    }

    /// Which of `points` a soldier can walk, mantle or drop to from `seed` without a step that `blocked` forbids.
    pub fn reachable(&self, seed: Point, points: &[Point], ledges: &Ledges, blocked: &dyn Fn(Point, Point) -> bool) -> Vec<bool> {
        let reached = self.flood(&[seed], ledges, blocked);
        points.iter().map(|&point| self.locate(point).is_some_and(|(triangle, _)| reached[triangle])).collect()
    }

    /// The walkable patches that `seeds` reach only through something `solid` stops at waist and chest height: per
    /// patch its area, its largest triangle's centre and its bounds. Developer tool (`audit-navigation`).
    pub fn cut_off(&self, seeds: &[Point], ledges: &Ledges, solid: &dyn Fn(Point, Point) -> bool) -> Vec<(f32, Point, [Point; 2], Vec<Point>)> {
        let every = self.flood(seeds, ledges, &|_, _| false);
        let open = self.open_flood(seeds, ledges, solid);
        let mut seen = vec![false; self.triangles.len()];
        let mut patches = Vec::new();
        for start in 0..self.triangles.len() {
            if seen[start] || !every[start] || open[start] { continue; }
            let mut gates = Vec::new();
            let (mut queue, mut area, mut largest, mut bounds) = (vec![start], 0., (0., self.triangles[start].centre), [[f32::INFINITY; 3], [f32::NEG_INFINITY; 3]]);
            seen[start] = true;
            while let Some(index) = queue.pop() {
                let (centre, size) = (self.triangles[index].centre, self.area(index));
                area += size;
                if size > largest.0 { largest = (size, centre); }
                for axis in 0..3 {
                    bounds[0][axis] = bounds[0][axis].min(centre[axis]);
                    bounds[1][axis] = bounds[1][axis].max(centre[axis]);
                }
                for corner in 0..3 {
                    let Some(next) = self.triangles[index].neighbors[corner] else { continue };
                    if open[next] {
                        let points = self.triangles[index].points;
                        gates.push(lerp(points[(corner + 1) % 3], points[(corner + 2) % 3], 0.5));
                    }
                    if !seen[next] && every[next] && !open[next] { seen[next] = true; queue.push(next); }
                }
            }
            patches.push((area, largest.1, bounds, gates));
        }
        patches.sort_by(|a, b| b.0.total_cmp(&a.0));
        patches
    }

    /// `flood` that crosses an edge only where a body fits: some point of it is free of `solid` from both centres.
    fn open_flood(&self, seeds: &[Point], ledges: &Ledges, solid: &dyn Fn(Point, Point) -> bool) -> Vec<bool> {
        let mut reached = vec![false; self.triangles.len()];
        let mut open: Vec<usize> = seeds.iter().filter_map(|&seed| self.locate(seed).filter(|&(_, at)| distance(at, seed) <= 2.))
            .map(|(triangle, _)| triangle).collect();
        while let Some(index) = open.pop() {
            if reached[index] { continue; }
            reached[index] = true;
            open.extend((0..3).filter_map(|corner| self.passage(index, corner, solid)).filter(|&next| !reached[next]));
            for &exit in ledges.exits.get(&index).into_iter().flatten() {
                let ledge = ledges.list[exit];
                if ledge.lower == index && ledge.climbable() { open.push(ledge.upper); }
                if ledge.upper == index { open.push(ledge.lower); }
            }
        }
        reached
    }

    /// The triangles walked, mantled or dropped to from `seeds`, each step between centres unless `blocked`.
    fn flood(&self, seeds: &[Point], ledges: &Ledges, blocked: &dyn Fn(Point, Point) -> bool) -> Vec<bool> {
        let mut reached = vec![false; self.triangles.len()];
        let mut open: Vec<usize> = seeds.iter().filter_map(|&seed| self.locate(seed).filter(|&(_, at)| distance(at, seed) <= 2.))
            .map(|(triangle, _)| triangle).collect();
        while let Some(triangle) = open.pop() {
            if reached[triangle] { continue; }
            reached[triangle] = true;
            let passes = |next: usize| !reached[next] && !blocked(self.triangles[triangle].centre, self.triangles[next].centre);
            open.extend(self.triangles[triangle].neighbors.iter().flatten().copied().filter(|&next| passes(next)));
            for &index in ledges.exits.get(&triangle).into_iter().flatten() {
                let ledge = ledges.list[index];
                if ledge.lower == triangle && ledge.climbable() && passes(ledge.upper) { open.push(ledge.upper); }
                if ledge.upper == triangle && passes(ledge.lower) { open.push(ledge.lower); }
            }
        }
        reached
    }

    /// The ledges soldiers drop down: pairs of facing boundary edges 1 to 4 m apart in height and a wall's width
    /// apart across; and the game's links, which they also mantle up. `clear` (from foot to top, above both) must
    /// find nothing in the way.
    pub fn ledges(&self, clear: impl Fn(Point, Point) -> bool) -> Ledges {
        struct Border {
            triangle: usize,
            a: Point,
            b: Point,
            outward: Point,
        }
        let mut borders = Vec::new();
        for (index, triangle) in self.triangles.iter().enumerate() {
            for corner in 0..3 {
                if triangle.neighbors[corner].is_some() {
                    continue;
                }
                let (a, b) = (triangle.points[(corner + 1) % 3], triangle.points[(corner + 2) % 3]);
                let along = sub(b, a);
                let length = along[0].hypot(along[2]);
                if length < 1e-3 {
                    continue;
                }
                let mut outward = [along[2] / length, 0., -along[0] / length];
                if dot(outward, sub(triangle.centre, a)) > 0. {
                    outward = [-outward[0], 0., -outward[2]];
                }
                borders.push(Border { triangle: index, a, b, outward });
            }
        }
        let cell = |p: Point| ((p[0] / 2.).floor() as i32, (p[2] / 2.).floor() as i32);
        let mut grid: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (index, border) in borders.iter().enumerate() {
            grid.entry(cell(lerp(border.a, border.b, 0.5))).or_default().push(index);
        }
        // Connected-component sizes of the triangle mesh so one-way drops never trap a bot on a tiny
        // disconnected island (such as a stray navmesh sliver inside a crate or under a floor).
        let mut comp = vec![usize::MAX; self.triangles.len()];
        let mut comp_size = Vec::new();
        let mut queue = std::collections::VecDeque::new();
        for start in 0..self.triangles.len() {
            if comp[start] != usize::MAX { continue; }
            let id = comp_size.len();
            comp[start] = id;
            queue.push_back(start);
            let mut count = 0usize;
            while let Some(cur) = queue.pop_front() {
                count += 1;
                for next in self.triangles[cur].neighbors.into_iter().flatten() {
                    if comp[next] == usize::MAX {
                        comp[next] = id;
                        queue.push_back(next);
                    }
                }
            }
            comp_size.push(count);
        }
        let fits = |ledge: &Ledge| {
            let (bottom, upper) = (ledge.foot_centre(), ledge.top_centre());
            let above = |p: Point, height: f32| [p[0], upper[1] + height, p[2]];
            let foot_clear = clear([bottom[0], bottom[1] + 0.25, bottom[2]], [bottom[0], bottom[1] + 1.7, bottom[2]]);
            let not_boxed = [[0.8, 0.], [-0.8, 0.], [0., 0.8], [0., -0.8]].iter().any(|&[dx, dz]| {
                clear([bottom[0], bottom[1] + 0.9, bottom[2]], [bottom[0] + dx, bottom[1] + 0.9, bottom[2] + dz])
            });
            clear(above(bottom, 1.), above(upper, 1.))
                && clear(above(upper, 0.2), above(upper, 1.7))
                && clear(above(bottom, 1.), [bottom[0], bottom[1] + 0.3, bottom[2]])
                && foot_clear
                && not_boxed
        };
        let mut ledges = Ledges::default();
        let mut add = |ledge: Ledge| {
            let index = ledges.list.len();
            ledges.list.push(ledge);
            ledges.exits.entry(ledge.lower).or_default().push(index);
            ledges.exits.entry(ledge.upper).or_default().push(index);
        };
        for foot in &borders {
            let along = sub(foot.b, foot.a);
            let length = along[0].hypot(along[2]);
            let direction = [along[0] / length, 0., along[2] / length];
            let (x, z) = cell(lerp(foot.a, foot.b, 0.5));
            let nearby = (x - 2..=x + 2).flat_map(|x| (z - 2..=z + 2).map(move |z| (x, z)));
            for top in nearby.filter_map(|key| grid.get(&key)).flatten().map(|&index| &borders[index]) {
                // Facing edges: each one's outside lies towards the other.
                if dot(foot.outward, top.outward) > -0.95 {
                    continue;
                }
                let across = dot(sub(lerp(top.a, top.b, 0.5), foot.a), foot.outward);
                if !LEDGE_GAP.contains(&across) {
                    continue;
                }
                // The part of the top edge beside the foot edge.
                let project = |p: Point| dot(sub(p, foot.a), direction);
                let (low, high) = {
                    let (u, v) = (project(top.a), project(top.b));
                    (u.min(v).max(0.), u.max(v).min(length))
                };
                if high - low < MIN_LEDGE_WIDTH {
                    continue;
                }
                let on_top = |t: f32| {
                    let (u, v) = (project(top.a), project(top.b));
                    lerp(top.a, top.b, ((t - u) / (v - u)).clamp(0., 1.))
                };
                let ledge = Ledge {
                    foot: [lerp(foot.a, foot.b, low / length), lerp(foot.a, foot.b, high / length)],
                    top: [on_top(low), on_top(high)],
                    link: None,
                    lower: foot.triangle,
                    upper: top.triangle,
                };
                let rise = ledge.rise();
                let safe_island = self.triangles.len() < 100
                    || comp[ledge.lower] == comp[ledge.upper]
                    || comp_size[comp[ledge.lower]] >= 25;
                if (MIN_RISE..=MAX_DROP).contains(&rise) && safe_island && fits(&ledge) {
                    add(ledge);
                }
            }
        }
        // Each link climbs from the floor at its foot edge to the one at its top edge.
        let mut floors: HashMap<(i32, i32), Vec<usize>> = HashMap::new();
        for (index, triangle) in self.triangles.iter().enumerate() {
            let low = cell(std::array::from_fn(|axis| triangle.points.iter().map(|p| p[axis]).fold(f32::INFINITY, f32::min)));
            let high = cell(std::array::from_fn(|axis| triangle.points.iter().map(|p| p[axis]).fold(f32::NEG_INFINITY, f32::max)));
            for x in low.0..=high.0 {
                for z in low.1..=high.1 { floors.entry((x, z)).or_default().push(index); }
            }
        }
        let floor = |p: Point| {
            let (triangle, at) = self.nearest(floors.get(&cell(p))?.iter().copied(), p)?;
            (distance(at, p) <= LINK_SNAP).then_some(triangle)
        };
        for &link in &self.links {
            let foot_mid = lerp(link.foot[0], link.foot[1], 0.5);
            let top_mid = lerp(link.top[0], link.top[1], 0.5);
            let rise = top_mid[1] - foot_mid[1];
            let flat_span = (top_mid[0] - foot_mid[0]).hypot(top_mid[2] - foot_mid[2]);
            if !(MIN_LINK_RISE..=MAX_DROP).contains(&rise) || flat_span > 3.0 {
                continue;
            }
            let ledge = Ledge { foot: link.foot, top: link.top, link: (rise <= MAX_CLIMB).then_some(link), lower: 0, upper: 0 };
            let (Some(lower), Some(upper)) = (floor(ledge.foot_centre()), floor(ledge.top_centre())) else { continue };
            let ledge = Ledge { lower, upper, ..ledge };
            if lower != upper && fits(&ledge) {
                add(ledge);
            }
        }
        ledges
    }

    /// The walkable point nearest to `p`, if one lies within 2 m.
    pub fn snap(&self, p: Point) -> Option<Point> {
        self.locate_nearby(p).map(|(_, at)| at).filter(|&at| distance_sq(at, p) <= 4.)
    }

    /// The walked points from `from` towards `to`; without a way there, towards the reached triangle nearest to it.
    pub fn route(&self, from: Point, to: Point) -> Vec<Point> {
        let Some((start, origin, goal, destination)) = self.ends(from, to) else {
            return Vec::new();
        };
        let (corridor, destination) = self.search(start, goal, destination, None, false, &|_| 0., &|_, _| false);
        let triangles: Vec<usize> = corridor.iter().map(|&(triangle, _)| triangle).collect();
        self.walk(&triangles, origin, from, destination, &|_, _| false)
    }

    /// `route` that also mantles up and drops down `ledges`.
    #[cfg(test)]
    pub fn route_over(&self, ledges: &Ledges, from: Point, to: Point) -> Vec<Leg> {
        self.route_over_weighted(ledges, from, to, &|_| 0.)
    }

    /// `route_over` where crossing near a point `p` costs `1 + extra(p)` times its length, `extra(p) >= 0`: a route
    /// that avoids areas without forbidding them.
    #[cfg(test)]
    pub fn route_over_weighted(&self, ledges: &Ledges, from: Point, to: Point, extra: &dyn Fn(Point) -> f32) -> Vec<Leg> {
        self.route_over_avoiding(ledges, true, from, to, extra, &|_, _| false)
    }

    /// `route_over_weighted` that never steps from one triangle (or ledge end) to the next across a segment for
    /// which `blocked(from, to)` holds, such as a closed door: without another way, the route ends at the reached
    /// triangle nearest the goal.
    pub fn route_over_avoiding(&self, ledges: &Ledges, can_mantle: bool, from: Point, to: Point, extra: &dyn Fn(Point) -> f32,
        blocked: &dyn Fn(Point, Point) -> bool) -> Vec<Leg> {
        let Some((start, origin, goal, destination)) = self.ends(from, to) else {
            return Vec::new();
        };
        let (mut corridor, mut end) = self.search(start, goal, destination, Some((ledges, can_mantle)), false, extra, blocked);
        // Some ways lead up over a walkway and down again, such as the one out of Zoo's first defender spawn.
        if can_mantle && corridor.last().is_some_and(|&(triangle, _)| triangle != goal) {
            (corridor, end) = self.search(start, goal, destination, Some((ledges, can_mantle)), true, extra, blocked);
        }
        let destination = end;
        let mut legs = Vec::new();
        let (mut at, mut stand) = (origin, from);
        let mut piece = vec![corridor[0].0];
        for &(triangle, step) in &corridor[1..] {
            let Step::Ledge(index, up) = step else {
                piece.push(triangle);
                continue;
            };
            let ledge = ledges.list[index];
            // Ledge edges are triangle borders, where rounding can put a point just outside its triangle and fail
            // the trace; the walk ends a little inside instead.
            let inward = ledge.inward();
            let inside = |p: Point, side: f32| [p[0] + inward[0] * side * LEDGE_INSET, p[1], p[2] + inward[2] * side * LEDGE_INSET];
            let (entry, exit) = if up { (inside(ledge.foot_centre(), -1.), ledge.top_centre()) } else { (inside(ledge.top_centre(), 1.), ledge.foot_centre()) };
            let walk = self.walk(&piece, at, stand, entry, blocked);
            let reached = walk.last().copied().unwrap_or(stand);
            legs.extend(walk.into_iter().map(Leg::Walk));
            // A soldier mantles or drops only at the ledge: a route whose walk falls short ends where it stops.
            if distance(reached, entry) > LEDGE_REACH {
                return legs;
            }
            legs.push(if up { Leg::Climb(ledge) } else { Leg::Drop(ledge) });
            (at, stand, piece) = (exit, exit, vec![triangle]);
        }
        legs.extend(self.walk(&piece, at, stand, destination, blocked).into_iter().map(Leg::Walk));
        legs
    }

    fn ends(&self, from: Point, to: Point) -> Option<(usize, Point, usize, Point)> {
        let (start, origin) = self.locate(from)?;
        if distance(origin, from) > 2. {
            return None;
        }
        let (goal, destination) = self.locate(to)?;
        Some((start, origin, goal, destination))
    }

    /// A* over triangle centres, and over `ledges` when given; a step towards a triangle costs `1 + extra` of its
    /// centre times its length. Returns the corridor with how it enters each triangle, ending at the goal or the
    /// reached triangle nearest to it, and the point to walk to there.
    fn search(&self, start: usize, goal: usize, destination: Point, ledges: Option<(&Ledges, bool)>, over: bool, extra: &dyn Fn(Point) -> f32,
        blocked: &dyn Fn(Point, Point) -> bool) -> (Vec<(usize, Step)>, Point) {
        let heuristic = |i: usize| distance(self.triangles[i].centre, destination);
        SEARCH_SCRATCH.with(|cell| {
            let mut s = cell.borrow_mut();
            let stamp = s.reset(self.triangles.len());
            s.seen[start] = stamp;
            s.costs[start] = 0.;
            s.previous[start] = None;
            s.queue.push((Reverse((heuristic(start) * 1000.) as i64), start));
            let mut best = start;
            let mut best_h = heuristic(start);
            while let Some((_, current)) = s.queue.pop() {
                if s.closed[current] == stamp {
                    continue;
                }
                s.closed[current] = stamp;
                let ch = heuristic(current);
                if ch < best_h {
                    best = current;
                    best_h = ch;
                }
                if current == goal {
                    best = goal;
                    break;
                }
                let centre = self.triangles[current].centre;
                let base_cost = s.costs[current];
                let edges = self.triangles[current].neighbors.into_iter().flatten()
                    .map(|next| (next, Step::Edge, distance(centre, self.triangles[next].centre)));
                let crossings = ledges.into_iter().flat_map(|(ledges, can_mantle)| {
                    ledges.exits.get(&current).into_iter().flatten().filter_map(move |&index| {
                        let ledge = ledges.list[index];
                        if can_mantle && ledge.lower == current && ledge.climbable()
                            && (over || destination[1] > ledge.foot_centre()[1] + 0.5
                                && ledge.top_centre()[1] <= destination[1] + 0.5)
                        {
                            Some((ledge.upper, Step::Ledge(index, true), distance(centre, ledge.foot_centre()) + ledge.rise() * CLIMB_RISE_WEIGHT + CLIMB_COST))
                        } else if ledge.upper == current {
                            Some((ledge.lower, Step::Ledge(index, false), distance(centre, ledge.top_centre()) + ledge.rise() + DROP_COST))
                        } else {
                            None
                        }
                    })
                });
                for (next, step, length) in edges.chain(crossings) {
                    if s.closed[next] == stamp || blocked(centre, self.triangles[next].centre) {
                        continue;
                    }
                    let cost = base_cost + length * (1. + extra(self.triangles[next].centre).max(0.));
                    if s.seen[next] == stamp && cost >= s.costs[next] {
                        continue;
                    }
                    s.seen[next] = stamp;
                    s.costs[next] = cost;
                    s.previous[next] = Some((current, step));
                    s.queue.push((Reverse(((cost + heuristic(next)) * 1000.) as i64), next));
                }
            }
            let destination = if best == goal { destination } else { self.triangles[best].centre };
            let mut corridor = vec![(best, Step::Edge)];
            while let Some((triangle, step)) = s.previous[corridor.last().unwrap().0] {
                corridor.last_mut().unwrap().1 = step;
                corridor.push((triangle, Step::Edge));
            }
            corridor.reverse();
            (corridor, destination)
        })
    }

    /// The walked points through a corridor of neighbouring triangles from `origin`, the walkable point under
    /// `from`, to `destination`. A shortcut past a portal must not cross a `blocked` segment, which the corridor
    /// itself goes around.
    fn walk(&self, corridor: &[usize], origin: Point, from: Point, destination: Point, blocked: &dyn Fn(Point, Point) -> bool) -> Vec<Point> {
        let (start, best) = (corridor[0], *corridor.last().unwrap());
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
            let limit = (index + 16).min(portals.len());
            for next in (index..limit).rev() {
                if next > index && blocked(at, portals[next].1) { continue; }
                if let Some(trace) = self.trace(triangle, at, portals[next].1) {
                    chosen = Some((next, trace));
                    break;
                }
            }
            // Rounding can fail every trace in sliver triangles; the next portal lies on the triangle's own border.
            let (next, (end, points)) = chosen.unwrap_or_else(|| (index, (portals[index].0, vec![portals[index].1])));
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
    fn a_trace_from_a_shared_edge_continues_into_the_next_triangle() {
        // A square of two triangles; the start lies on their shared diagonal, rounded just outside the first.
        let mesh = Navigation::new(vec![[0., 0., 0.], [2., 0., 0.], [2., 0., 2.], [0., 0., 2.]], vec![[0, 1, 2], [0, 2, 3]], Vec::new()).unwrap();
        let (end, points) = mesh.trace(0, [1., 0., 1.0001], [0.5, 0., 1.5]).expect("the trace crosses the diagonal");
        assert_eq!(end, 1);
        assert_eq!(points.last(), Some(&[0.5, 0., 1.5]));
    }

    #[test]
    fn the_floor_below_a_jump_is_the_highest_one_under_the_feet() {
        // A ground floor with a raised platform over its far half.
        let vertices = vec![[0., 0., 0.], [8., 0., 0.], [8., 0., 8.], [0., 0., 8.], [4., 2., 0.], [8., 2., 0.], [8., 2., 8.], [4., 2., 8.]];
        let mesh = Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]], Vec::new()).unwrap();
        assert_eq!(mesh.floor_below([2., 1.05, 2.5]), Some([2., 0., 2.5]));
        assert_eq!(mesh.floor_below([6., 3.05, 2.5]), Some([6., 2., 2.5]), "on the platform");
        assert_eq!(mesh.floor_below([6., 1.05, 2.5]), Some([6., 0., 2.5]), "below the platform");
        assert_eq!(mesh.floor_below([-0.5, 1., 2.]), Some([-0.5, 0., 2.]), "beside a wall");
        assert_eq!(mesh.floor_below([-3., 1., 2.]), None);
    }

    #[test]
    fn an_edge_with_a_third_triangle_links_only_the_first_two() {
        // Three triangles fan out from the edge 0-1, as stacked walkways do in the game's navigation.
        let vertices = vec![[0., 0., 0.], [1., 0., 0.], [0.5, 0., 1.], [0.5, 0., -1.], [0.5, 1., 0.5]];
        let mesh = Navigation::new(vertices, vec![[0, 1, 2], [1, 0, 3], [0, 1, 4]], Vec::new()).unwrap();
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
                if path.extension().is_none_or(|extension| extension != "bcnav") { continue; }
                let mesh = Navigation::read(&std::fs::read(&path).unwrap()).unwrap();
                assert!(!mesh.triangles.is_empty(), "{}", path.display());
            }
        }
    }

    #[test]
    fn a_bridge_joins_floor_on_both_sides_of_a_gap() {
        let vertices = vec![[0., 0., 0.], [2., 0., 0.], [2., 0., 2.], [0., 0., 2.], [0., 0., 3.], [2., 0., 3.], [2., 0., 5.], [0., 0., 5.]];
        let mut mesh = Navigation::new(vertices, vec![[0, 1, 2], [0, 2, 3], [4, 5, 6], [4, 6, 7]], Vec::new()).unwrap();
        let (from, to) = ([1., 0., 0.5], [1., 0., 4.5]);
        assert!(mesh.route(from, to).last().unwrap()[2] <= 2.01, "the gap stops the route");
        assert!(!mesh.bridge([[[0., 0., 2.], [2., 0., 2.]], [[0., 0., 9.], [2., 0., 9.]]]), "no such edge");
        assert!(mesh.bridge([[[0., 0., 2.], [2., 0., 2.]], [[0., 0., 3.], [2., 0., 3.]]]));
        assert!(distance(*mesh.route(from, to).last().unwrap(), to) < 0.01);
        assert!(distance(*mesh.route(to, from).last().unwrap(), from) < 0.01, "and back");
        assert!(mesh.snap([1., 0., 2.5]).is_some_and(|at| (at[2] - 2.5).abs() < 0.01), "the bridge is floor");
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn the_practice_navigation_leads_into_the_ability_area() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/navigation/season3/practice.bcnav");
        let mut mesh = Navigation::read(&std::fs::read(path).unwrap()).unwrap();
        let (lobby, hall) = ([-745., 25.14, 285.], [-747.3, 25.5, 252.]);
        assert!(distance(*mesh.route(lobby, hall).last().unwrap(), hall) > 2., "closed as built");
        assert!(mesh.bridge(ABILITY_AREA_ENTRANCE));
        assert!(distance(*mesh.route(lobby, hall).last().unwrap(), hall) < 0.6);
        assert!(distance(*mesh.route(hall, lobby).last().unwrap(), lobby) < 0.6);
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
        Navigation::new(vertices, triangles, Vec::new()).unwrap()
    }

    /// Two lanes 1 m wide either side of a 3 m wide pillar, between open rows at z = 0..1 and z = 9..10.
    fn two_lanes() -> Navigation {
        let vertices: Vec<Point> = (0..11).flat_map(|z| (0..6).map(move |x| [x as f32, 0., z as f32])).collect();
        let mut triangles = Vec::new();
        for z in 0..10 {
            for x in 0..5 {
                if (1..9).contains(&z) && (1..4).contains(&x) { continue; }
                let a = z * 6 + x;
                triangles.extend([[a, a + 1, a + 7], [a, a + 7, a + 6]]);
            }
        }
        Navigation::new(vertices, triangles, Vec::new()).unwrap()
    }

    #[test]
    fn a_weighted_route_takes_the_other_lane() {
        let mesh = two_lanes();
        let ledges = Ledges::default();
        let (from, to) = ([1.5, 0., 0.5], [1.5, 0., 9.5]);
        // The corners between the end rows sit beside the pillar: x < 1 on the left lane, x > 4 on the right.
        let lane = |legs: &[Leg]| legs[1..legs.len() - 1].first().map(|leg| leg.end()[0] > 2.5);
        let plain = mesh.route_over(&ledges, from, to);
        assert_eq!(lane(&plain), Some(false), "the left lane is shorter: {plain:?}");
        let avoided = mesh.route_over_weighted(&ledges, from, to, &|p| if p[0] < 1. && (1. ..9.).contains(&p[2]) { 2. } else { 0. });
        assert_eq!(lane(&avoided), Some(true), "{avoided:?}");
        assert!(distance(avoided.last().unwrap().end(), to) < 0.001);
    }

    #[test]
    fn a_blocked_crossing_sends_the_route_down_the_other_lane_or_stops_it() {
        let mesh = two_lanes();
        let ledges = Ledges::default();
        let (from, to) = ([1.5, 0., 0.5], [1.5, 0., 9.5]);
        let lane = |legs: &[Leg]| legs[1..legs.len() - 1].first().map(|leg| leg.end()[0] > 2.5);
        // A closed door across the left lane: the route takes the right one.
        let left_door = |a: Point, b: Point| a[0] < 2.5 && b[0] < 2.5 && (a[2] - 5.) * (b[2] - 5.) < 0.;
        let around = mesh.route_over_avoiding(&ledges, true, from, to, &|_| 0., &left_door);
        assert_eq!(lane(&around), Some(true), "{around:?}");
        assert!(distance(around.last().unwrap().end(), to) < 0.001);
        // Doors across both lanes: the route ends short of the goal instead of passing through.
        let both = |a: Point, b: Point| (a[2] - 5.) * (b[2] - 5.) < 0.;
        let stopped = mesh.route_over_avoiding(&ledges, true, from, to, &|_| 0., &both);
        assert!(stopped.iter().all(|leg| leg.end()[2] < 5.), "{stopped:?}");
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
            Vec::new(),
        )
        .unwrap();
        assert!(mesh.trace(0, [0.25, 0., 0.25], [0.5, 3., 0.5]).is_none());
        assert!(mesh.route([0.25, 0., 0.25], [0.5, 3., 0.5]).iter().all(|p| p[1] == 0.));
    }

    #[test]
    fn a_baked_file_reads_into_connected_triangles() {
        let mut bytes = b"BCNAV2\0\0".to_vec();
        bytes.extend(4u32.to_le_bytes());
        for vertex in [[0f32, 0., 0.], [2., 0., 0.], [2., 0., 2.], [0., 0., 2.]] {
            for coordinate in vertex { bytes.extend(coordinate.to_le_bytes()); }
        }
        bytes.extend(2u32.to_le_bytes());
        for triangle in [[0u32, 1, 2], [0, 2, 3]] {
            for index in triangle { bytes.extend(index.to_le_bytes()); }
        }
        let mut outside = bytes.clone();
        *outside.last_mut().unwrap() = 1;
        outside.extend(0u32.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        for point in [[0f32, 0., 0.], [0., 0., 1.], [1., 1.5, 0.], [1., 1.5, 1.]] {
            for coordinate in point { bytes.extend(coordinate.to_le_bytes()); }
        }
        let mesh = Navigation::read(&bytes).unwrap();
        assert_eq!(mesh.triangles.len(), 2);
        assert!(mesh.triangles[0].neighbors.contains(&Some(1)), "the shared edge links both triangles");
        assert_eq!(mesh.links, [Link { foot: [[0., 0., 0.], [0., 0., 1.]], top: [[1., 1.5, 0.], [1., 1.5, 1.]] }]);
        assert!(Navigation::read(&bytes[..bytes.len() - 1]).is_err());
        assert!(Navigation::read(&outside).is_err(), "an index past the vertices");
    }

    #[test]
    fn route_climbs_only_when_destination_is_higher_never_vaulting_over_same_level_obstacles() {
        // Two ground platforms (y = 0) at x=0..2 and x=4..6 connected around via z=2..4,
        // plus a raised box (y = 1.5) in the middle (x=2..4, z=0..2) with a climbable link up to it
        // and a drop off the other side.
        let vertices = vec![
            // Left ground (0..3)
            [0., 0., 0.], [2., 0., 0.], [2., 0., 2.], [0., 0., 2.],
            // Raised box at y=1.5 (4..7)
            [2.1, 1.5, 0.], [3.9, 1.5, 0.], [3.9, 1.5, 2.], [2.1, 1.5, 2.],
            // Right ground (8..11)
            [4., 0., 0.], [6., 0., 0.], [6., 0., 2.], [4., 0., 2.],
            // Back hallway connecting left and right ground around the box (12..15)
            [0., 0., 4.], [2., 0., 4.], [4., 0., 4.], [6., 0., 4.],
        ];
        let triangles = vec![
            [0, 1, 2], [0, 2, 3],
            [4, 5, 6], [4, 6, 7],
            [8, 9, 10], [8, 10, 11],
            [3, 2, 13], [3, 13, 12],
            [2, 11, 14], [2, 14, 13],
            [11, 10, 15], [11, 15, 14],
        ];
        let links = vec![
            Link { foot: [[1.9, 0., 0.5], [1.9, 0., 1.5]], top: [[2.2, 1.5, 0.5], [2.2, 1.5, 1.5]] },
            Link { foot: [[4.1, 0., 0.5], [4.1, 0., 1.5]], top: [[3.8, 1.5, 0.5], [3.8, 1.5, 1.5]] },
        ];
        let mesh = Navigation::new(vertices, triangles, links).unwrap();
        let ledges = mesh.ledges(|_, _| true);
        // Same-level goal on the right ground: must NOT climb/vault onto the raised box.
        let flat = mesh.route_over(&ledges, [1., 0., 1.], [5., 0., 1.]);
        assert!(flat.iter().all(|leg| !matches!(leg, Leg::Climb(_))), "must not vault over box for same-level goal: {flat:?}");
        // Goal actually on top of the raised box (y=1.5): MUST climb up to it.
        let high = mesh.route_over(&ledges, [1., 0., 1.], [3., 1.5, 1.]);
        assert!(high.iter().any(|leg| matches!(leg, Leg::Climb(_))), "must climb up to higher destination: {high:?}");
        let shield = mesh.route_over_avoiding(&ledges, false, [1., 0., 1.], [3., 1.5, 1.], &|_| 0., &|_, _| false);
        assert!(shield.iter().all(|leg| !matches!(leg, Leg::Climb(_))), "{shield:?}");
        // With the hallway shut, the box is the only way to the same-level goal.
        let hallway = |a: Point, b: Point| (a[2] > 2.) != (b[2] > 2.);
        let over = mesh.route_over_avoiding(&ledges, true, [1., 0., 1.], [5., 0., 1.], &|_| 0., &hallway);
        assert!(over.iter().any(|leg| matches!(leg, Leg::Climb(_))) && over.last().is_some_and(|leg| distance(leg.end(), [5., 0., 1.]) < 0.1),
            "must climb over when no other way leads there: {over:?}");
        // What a shut door cuts off is not reachable.
        let shut = |a: Point, b: Point| (a[0] > 2.05) != (b[0] > 2.05);
        let goals = [[1., 0., 3.], [5., 0., 1.], [3., 1.5, 1.]];
        assert_eq!(mesh.reachable([1., 0., 1.], &goals, &ledges, &shut), [true, false, false]);
        assert_eq!(mesh.reachable([1., 0., 1.], &goals, &ledges, &|_, _| false), [true; 3]);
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
