//! Static map collision: a triangle bounding-volume hierarchy for line-of-sight and shot segment queries.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock, Weak},
};

use crate::build::{Build, CheckpointDoor, MatchMap, SpawnZone};
use super::bots::point_in_polygon_2d;

type Vec3 = [f32; 3];
type MapKey = (&'static str, &'static str);

/// Number of idle map collision trees kept hot in RAM after their matches end.
/// Active matches always keep their own `Arc<Shape>` alive regardless of this limit.
const DEFAULT_MAX_CACHED_MAPS: usize = 4;

fn max_cached_maps() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var("XD_COLLISION_CACHE_MAPS")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(1, 64))
            .unwrap_or(DEFAULT_MAX_CACHED_MAPS)
    })
}

#[derive(Default)]
struct Cache {
    /// Weak refs to every currently resident map tree so active matches share one `Shape`
    /// even when evicted from the idle LRU.
    active: HashMap<MapKey, Weak<Shape>>,
    /// Bounded LRU of recently used map trees; oldest entries drop when idle.
    lru: VecDeque<(MapKey, Arc<Shape>)>,
    /// Per-map build lock so concurrent cold loads of the same map build only once
    /// without blocking warm lookups on other maps.
    building: HashMap<MapKey, Arc<Mutex<()>>>,
}

impl Cache {
    fn touch(&mut self, key: MapKey, shape: &Arc<Shape>) {
        self.touch_with_limit(key, shape, max_cached_maps());
    }

    fn touch_with_limit(&mut self, key: MapKey, shape: &Arc<Shape>, limit: usize) {
        if let Some(pos) = self.lru.iter().position(|(k, _)| *k == key) {
            self.lru.remove(pos);
        }
        self.lru.push_back((key, Arc::clone(shape)));
        while self.lru.len() > limit {
            self.lru.pop_front();
        }
        self.active.insert(key, Arc::downgrade(shape));
        self.active.retain(|_, w| w.strong_count() > 0);
    }

    fn get(&mut self, key: MapKey) -> Option<Arc<Shape>> {
        if let Some(pos) = self.lru.iter().position(|(k, _)| *k == key) {
            let (k, shape) = self.lru.remove(pos).expect("lru entry");
            self.lru.push_back((k, Arc::clone(&shape)));
            return Some(shape);
        }
        if let Some(shape) = self.active.get(&key).and_then(Weak::upgrade) {
            self.touch(key, &shape);
            return Some(shape);
        }
        None
    }

    fn is_loaded(&self, key: MapKey) -> bool {
        self.lru.iter().any(|(k, _)| *k == key)
            || self.active.get(&key).is_some_and(|w| w.strong_count() > 0)
    }

    fn build_lock(&mut self, key: MapKey) -> Arc<Mutex<()>> {
        Arc::clone(self.building.entry(key).or_insert_with(|| Arc::new(Mutex::new(()))))
    }
}

/// Baked collision file paths by build and match map; trees are loaded on demand and bounded by `CACHE`
/// so all ~20 maps do not accumulate permanently in RAM.
static MAPS: OnceLock<HashMap<MapKey, PathBuf>> = OnceLock::new();
static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(|| Mutex::new(Cache::default()));

/// Finds `<data>/collision/<build>/<map>.bccol` for every match map with loading data; the server calls this once
/// at startup. Returns the maps without a baked file: their matches see no enemies and test no walls.
pub fn load(data: &Path) -> anyhow::Result<Vec<String>> {
    let (mut maps, mut missing) = (HashMap::new(), Vec::new());
    for build in crate::build::all() {
        for map in build.matchmaking.maps.iter().filter(|map| map.loading.is_some()) {
            let path = data.join("collision").join(&build.name).join(format!("{}.bccol", map.key));
            if path.is_file() {
                maps.insert((build.name.as_str(), map.key.as_str()), path);
            } else {
                missing.push(format!("{}/{}", build.name, map.key));
            }
        }
    }
    MAPS.set(maps).map_err(|_| anyhow::anyhow!("map collision is already loaded"))?;
    Ok(missing)
}

/// Which of a map's doors stand open in a match.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Openings {
    /// Escort checkpoints whose doors are open, counted from the first.
    pub checkpoints: usize,
    /// Stages of spawn areas in use, counted from the opening ones: one sees through their doorways and
    /// shoots out of them, but not in ([`Query::Round`]). 0 in modes without spawn barriers.
    pub spawns: usize,
}

impl From<usize> for Openings {
    fn from(checkpoints: usize) -> Self { Self { checkpoints, spawns: 0 } }
}

/// Starts a cold map's collision build off the async runtime's worker threads.
pub fn warm(build: &'static Build, map: &'static MatchMap) -> Option<tokio::task::JoinHandle<Option<Collision>>> {
    let key = (build.name.as_str(), map.key.as_str());
    MAPS.get()?.get(&key)?;
    let loaded = CACHE.lock().expect("collision cache").is_loaded(key);
    (!loaded).then(|| tokio::task::spawn_blocking(move || for_map(build, map, Openings::default())))
}

/// The map's collision with the doors `opened` names open. The bake keeps spawn doors closed, while clients open
/// them, and checkpoint gates open, so a shut checkpoint door is a wall of ours.
pub fn for_map(build: &'static Build, map: &'static MatchMap, opened: impl Into<Openings>) -> Option<Collision> {
    let opened = opened.into();
    let key = (build.name.as_str(), map.key.as_str());
    let path = MAPS.get()?.get(&key)?;
    let shape = {
        let mut cache = CACHE.lock().expect("collision cache");
        if let Some(shape) = cache.get(key) {
            shape
        } else {
            let lock = cache.build_lock(key);
            drop(cache);
            let _guard = lock.lock().expect("collision build lock");
            let mut cache = CACHE.lock().expect("collision cache");
            if let Some(shape) = cache.get(key) {
                shape
            } else {
                drop(cache);
                let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
                let triangles = read_triangles(&bytes).unwrap_or_else(|error| panic!("invalid {}: {error:#}", path.display()));
                let checkpoints = escort_checkpoints(map);
                let stages = spawn_doorways(map);
                let checkpoint_doors: Vec<_> = checkpoints.iter().map(|checkpoint| checkpoint.doors.clone()).collect();
                let built = Collision::with_doorways_and_checkpoints(triangles, &stages, &checkpoint_doors);
                let shape = built.shape;
                CACHE.lock().expect("collision cache").touch(key, &shape);
                shape
            }
        }
    };
    let (checkpoints, stages) = (escort_checkpoints(map).len(), stage_count(map));
    Some(Collision {
        shape,
        opened: opened.checkpoints.min(checkpoints) as u8,
        spawns: opened.spawns.min(stages) as u8,
    })
}

fn escort_checkpoints(map: &MatchMap) -> &[crate::build::EscortCheckpoint] {
    map.loading.as_ref().and_then(|loading| loading.escort.as_ref()).map_or(&[], |escort| &escort.checkpoints)
}

/// Spawn area stages of the map: Escort's opening areas and one per checkpoint, or Zone Control's phases.
fn stage_count(map: &MatchMap) -> usize {
    let Some(loading) = &map.loading else { return 0 };
    let escort = loading.escort.as_ref().map_or(0, |escort| escort.checkpoints.len() + 1);
    escort.max(loading.zone_control.as_ref().map_or(0, |zones| zones.phases.len()))
}

/// The doorways with spawn barriers by stage, each running from `a` to `b` with the spawn room on its left. Both modes
/// place the same areas at the same stages.
fn spawn_doorways(map: &MatchMap) -> Vec<Vec<CheckpointDoor>> {
    let mut stages = vec![Vec::new(); stage_count(map)];
    let mut add = |stage: usize, doorways: &[CheckpointDoor], attackers: &[SpawnZone], defenders: &[SpawnZone]| for doorway in doorways {
        let mut doorway = doorway.clone();
        let zones: Vec<_> = attackers.iter().chain(defenders).collect();
        if !room_on_left(&doorway, &zones) { std::mem::swap(&mut doorway.a, &mut doorway.b); }
        if !stages[stage].contains(&doorway) { stages[stage].push(doorway); }
    };
    let Some(loading) = &map.loading else { return stages };
    if let Some(escort) = &loading.escort {
        add(0, &escort.spawn_doorways, &escort.attacker_spawn_zones, &escort.defender_spawn_zones);
        for (index, checkpoint) in escort.checkpoints.iter().enumerate() {
            add(index + 1, &checkpoint.spawn_doorways, &checkpoint.attacker_spawn_zones, &checkpoint.defender_spawn_zones);
        }
    }
    for (index, phase) in loading.zone_control.iter().flat_map(|zones| &zones.phases).enumerate() {
        add(index, &phase.spawn_doorways, &phase.attacker_spawn_zones, &phase.defender_spawn_zones);
    }
    stages
}

/// Whether the spawn room is on the left of a doorway: the side that reaches a spawn zone first, stepping away from
/// its middle. Some zones end several metres behind their doorway.
fn room_on_left(door: &CheckpointDoor, zones: &[&SpawnZone]) -> bool {
    let (dx, dz) = (door.b[0] - door.a[0], door.b[1] - door.a[1]);
    let length = dx.hypot(dz);
    let inside = |offset: f32| {
        let at = [(door.a[0] + door.b[0]) / 2. - dz / length * offset, (door.a[1] + door.b[1]) / 2. + dx / length * offset];
        let height = door.floor + 1.;
        zones.iter().any(|zone| (zone.floor - 0.5..zone.floor + zone.height).contains(&height) && point_in_polygon_2d(at, &zone.polygon))
    };
    (1..20).map(|step| step as f32 * 0.5).find_map(|offset| {
        let (left, right) = (inside(offset), inside(-offset));
        (left != right).then_some(left)
    }).unwrap_or(true)
}

#[inline(always)]
fn sub(a: Vec3, b: Vec3) -> Vec3 { [a[0] - b[0], a[1] - b[1], a[2] - b[2]] }
#[cfg(test)]
fn add(a: Vec3, b: Vec3) -> Vec3 { [a[0] + b[0], a[1] + b[1], a[2] + b[2]] }

/// Our map collision file: magic, quantization origin and step, vertex and triangle counts, u16 vertices,
/// each triangle corner's vertex index as the ZigZag varint difference to the corner before it, and one flag
/// byte per triangle (bit 0 blocks sight, bit 1 blocks shots).
fn read_triangles(bytes: &[u8]) -> anyhow::Result<Vec<([Vec3; 3], Blocks)>> {
    let mut r = crate::wire::Reader::new(bytes);
    anyhow::ensure!(r.bytes(8)? == b"BCCOL2\0\0", "not a BattleCat collision file");
    let mut float = || -> anyhow::Result<f32> { Ok(f32::from_le_bytes(r.bytes(4)?.try_into()?)) };
    let (origin, step) = ([float()?, float()?, float()?], [float()?, float()?, float()?]);
    anyhow::ensure!(origin.iter().chain(&step).all(|v| v.is_finite()) && step.iter().all(|&s| s >= 0.), "invalid collision quantization");
    let count = |r: &mut crate::wire::Reader| -> anyhow::Result<usize> { Ok(u32::from_le_bytes(r.bytes(4)?.try_into()?) as usize) };
    let (vertices, triangles) = (count(&mut r)?, count(&mut r)?);
    anyhow::ensure!(vertices <= 1 << 24 && triangles <= 1 << 24, "collision file too large");
    let vertex_bytes = r.bytes(6 * vertices)?;
    let points: Vec<Vec3> = vertex_bytes.chunks_exact(6).map(|v| std::array::from_fn(|axis| {
        origin[axis] + f32::from(u16::from_le_bytes([v[2 * axis], v[2 * axis + 1]])) * step[axis]
    })).collect();
    let mut corners = Vec::with_capacity(3 * triangles);
    let mut index = 0i64;
    for _ in 0..3 * triangles {
        let delta = r.varint()?;
        index = index.wrapping_add((delta >> 1) as i64 ^ -((delta & 1) as i64));
        let point = usize::try_from(index).ok().and_then(|index| points.get(index))
            .ok_or_else(|| anyhow::anyhow!("collision triangle index out of range"))?;
        corners.push(*point);
    }
    let flags = r.bytes(triangles)?;
    r.finish()?;
    let mut list = Vec::with_capacity(triangles);
    for (corners, &flag) in corners.chunks_exact(3).zip(flags) {
        anyhow::ensure!(flag & !3 == 0 && flag != 0, "invalid collision triangle flags");
        list.push(([corners[0], corners[1], corners[2]], Blocks { sight: flag & 1 != 0, shots: flag & 2 != 0 }));
    }
    Ok(list)
}

/// A closed door as a solid wall: two triangles from `a` to `b`, `height` metres above `floor`.
fn door_wall(door: &CheckpointDoor) -> [([Vec3; 3], Blocks); 2] {
    let (top, solid) = (door.floor + door.height, Blocks { sight: true, shots: true });
    let corners = [[door.a[0], door.floor, door.a[1]], [door.b[0], door.floor, door.b[1]], [door.b[0], top, door.b[1]], [door.a[0], top, door.a[1]]];
    [([corners[0], corners[1], corners[2]], solid), ([corners[0], corners[2], corners[3]], solid)]
}

/// A doorway's block as half-spaces, each a normal and its largest product: the doorway itself, 1 m to either side
/// for a door hung beside its barrier, and 30 cm down for a sunken sill.
fn doorway_block(door: &CheckpointDoor) -> [(Vec3, f32); 6] {
    let (dx, dz) = (door.b[0] - door.a[0], door.b[1] - door.a[1]);
    let length = dx.hypot(dz);
    let (along, across) = ([dx / length, 0., dz / length], [-dz / length, 0., dx / length]);
    let a = [door.a[0], 0., door.a[1]];
    let back = |n: Vec3| n.map(|v| -v);
    [(along, dot(along, a) + length), (back(along), -dot(along, a)), (across, dot(across, a) + 1.), (back(across), 1. - dot(across, a)),
        ([0., 1., 0.], door.floor + door.height), ([0., -1., 0.], 0.3 - door.floor)]
}

/// A checkpoint door's opening as half-spaces: the doorway span `[0, length]`, `1.4 m` to either side to match
/// [`in_door`], and `[floor, floor + height]` vertically so the floor beneath and lintel above stay intact.
/// Cuts a triangle along a block: the parts inside it and those outside.
fn cut(triangle: [Vec3; 3], block: &[(Vec3, f32)]) -> (Vec<[Vec3; 3]>, Vec<[Vec3; 3]>) {
    let fan = |polygon: &[Vec3]| -> Vec<[Vec3; 3]> { (2..polygon.len()).map(|i| [polygon[0], polygon[i - 1], polygon[i]]).collect() };
    let (mut inside, mut outside) = (triangle.to_vec(), Vec::new());
    for &(normal, limit) in block {
        let (mut kept, mut off) = (Vec::new(), Vec::new());
        for (i, &p) in inside.iter().enumerate() {
            let q = inside[(i + 1) % inside.len()];
            let (dp, dq) = (dot(normal, p) - limit, dot(normal, q) - limit);
            if dp <= 0. { kept.push(p); }
            if dp >= 0. { off.push(p); }
            if dp * dq < 0. {
                let t = dp / (dp - dq);
                let crossing = std::array::from_fn(|axis| p[axis] + (q[axis] - p[axis]) * t);
                kept.push(crossing);
                off.push(crossing);
            }
        }
        // Nothing beyond the block at all: the triangle stays whole.
        if kept.len() < 3 { return (Vec::new(), vec![triangle]); }
        outside.extend(fan(&off));
        inside = kept;
    }
    (fan(&inside), outside)
}

#[inline(always)]
fn dot(a: Vec3, b: Vec3) -> f32 { a[0] * b[0] + a[1] * b[1] + a[2] * b[2] }
#[inline(always)]
fn cross(a: Vec3, b: Vec3) -> Vec3 { [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]] }

/// The thickest slab sight and hit checks treat as a pane: logged glass is 6 cm, while spawn doors (8 cm and more)
/// must keep blocking.
const PANE: f32 = 0.065;

#[derive(Debug, Clone, Copy)]
struct Bounds {
    min: Vec3,
    max: Vec3,
}

impl Bounds {
    const EMPTY: Self = Self { min: [f32::INFINITY; 3], max: [f32::NEG_INFINITY; 3] };

    fn grow(&mut self, p: Vec3) {
        for (axis, value) in p.into_iter().enumerate() {
            self.min[axis] = self.min[axis].min(value);
            self.max[axis] = self.max[axis].max(value);
        }
    }

    fn merge(&mut self, other: &Bounds) {
        for axis in 0..3 {
            self.min[axis] = self.min[axis].min(other.min[axis]);
            self.max[axis] = self.max[axis].max(other.max[axis]);
        }
    }

    fn area(&self) -> f32 {
        let d = sub(self.max, self.min);
        if d[0] < 0. { return 0.; }
        d[0] * d[1] + d[1] * d[2] + d[2] * d[0]
    }

    /// Entry parameter of the segment `origin + t * direction` (t in [0, 1]), if it enters the box.
    #[inline(always)]
    fn enter(&self, origin: Vec3, inverse: Vec3) -> Option<f32> {
        self.enter_range(origin, inverse, 0., 1.)
    }

    /// Entry parameter of the sub-segment `t in [lo_t, hi_t]`, if it enters the box.
    #[inline(always)]
    fn enter_range(&self, origin: Vec3, inverse: Vec3, lo_t: f32, hi_t: f32) -> Option<f32> {
        let (mut near, mut far) = (lo_t, hi_t);
        for axis in 0..3 {
            let a = (self.min[axis] - origin[axis]) * inverse[axis];
            let b = (self.max[axis] - origin[axis]) * inverse[axis];
            // NaN from 0 * inf (origin on a slab plane, parallel ray) keeps the previous interval.
            let (lo, hi) = if a <= b { (a, b) } else { (b, a) };
            if lo > near { near = lo; }
            if hi < far { far = hi; }
            if near > far { return None; }
        }
        Some(near)
    }
}

#[derive(Debug, Clone, Copy)]
struct Node {
    bounds: Bounds,
    /// Leaf: first triangle index; inner: index of the second child (the first follows the node).
    start: u32,
    /// Triangle count of a leaf, 0 for an inner node.
    count: u32,
}

/// What a surface stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Blocks {
    pub sight: bool,
    pub shots: bool,
}

#[derive(Debug, Clone, Copy)]
struct Triangle {
    a: Vec3,
    ab: Vec3,
    ac: Vec3,
    blocks: Blocks,
    /// The Escort checkpoint whose door this triangle belongs to, counted from 1; 0 for the rest of the map.
    door: u8,
    /// The stage of spawn areas whose barrier doorway this triangle stands in, counted from 1; 0 elsewhere.
    spawn: u8,
}

/// Which surfaces a query tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Query {
    Sight,
    Shot,
    /// A weapon's round: a shot that leaves a spawn room in use through its doorways, shut as the bake has their doors,
    /// but does not enter it.
    Round,
}

#[derive(Clone)]
pub struct Collision {
    shape: Arc<Shape>,
    /// Checkpoints whose door triangles stop nothing.
    opened: u8,
    /// Spawn area stages whose doorways do not stop sight.
    spawns: u8,
}

struct Shape {
    triangles: Vec<Triangle>,
    /// The spawn doorways, facing their rooms, with the first stage that uses them: what stops [`Query::Round`]. The
    /// bake has no door in many of them.
    barriers: Vec<Triangle>,
    nodes: Vec<Node>,
}

const LEAF_SIZE: usize = 4;
const BINS: usize = 12;
/// Deeper ranges stay leaves, so a traversal never holds more than `MAX_DEPTH + 1` nodes.
const MAX_DEPTH: usize = 60;

impl Collision {
    #[cfg(test)]
    pub fn new(triangles: impl IntoIterator<Item = ([Vec3; 3], Blocks)>) -> Self {
        Self::with_doorways(triangles, &[])
    }

    /// Cuts the upright surfaces along the spawn areas' `doorways`, by stage, and tags the parts inside: barriers
    /// stand there, and the doors reach past them. The floor stays.
    #[cfg(test)]
    fn with_doorways(triangles: impl IntoIterator<Item = ([Vec3; 3], Blocks)>, doorways: &[Vec<CheckpointDoor>]) -> Self {
        Self::with_doorways_and_checkpoints(triangles, doorways, &[])
    }

    /// Stands a wall in each Escort checkpoint door (tagged with `door`), which goes once the checkpoint opens, and cuts
    /// upright surfaces along spawn-area `doorways` (tagged with `spawn`), so large triangles spanning past a doorway's
    /// edges or lintel don't leave unmarked blocking geometry inside the open doorway.
    fn with_doorways_and_checkpoints(
        triangles: impl IntoIterator<Item = ([Vec3; 3], Blocks)>,
        doorways: &[Vec<CheckpointDoor>],
        checkpoints: &[Vec<CheckpointDoor>],
    ) -> Self {
        let blocks: Vec<_> = doorways.iter().enumerate().flat_map(|(stage, doors)| doors.iter().map(move |door| (stage as u8 + 1, door)))
            .map(|(stage, door)| {
                let mut bounds = Bounds::EMPTY;
                for [x, z] in [door.a, door.b] {
                    bounds.grow([x - 1., door.floor - 0.3, z - 1.]);
                    bounds.grow([x + 1., door.floor + door.height, z + 1.]);
                }
                (stage, bounds, doorway_block(door))
            }).collect();
        let mut list: Vec<Triangle> = Vec::new();
        let mut add = |[a, b, c]: [Vec3; 3], blocks: Blocks, door: u8, spawn: u8| {
            let triangle = Triangle { a, ab: sub(b, a), ac: sub(c, a), blocks, door, spawn };
            if cross(triangle.ab, triangle.ac) != [0.; 3] { list.push(triangle); }
        };
        let walls = checkpoints.iter().enumerate().flat_map(|(index, doors)| {
            let door = u8::try_from(index + 1).expect("few checkpoints");
            doors.iter().flat_map(door_wall).map(move |(corners, kinds)| (corners, kinds, door))
        });
        for (corners, kinds, door) in triangles.into_iter().map(|(corners, kinds)| (corners, kinds, 0)).chain(walls) {
            let mut bounds = Bounds::EMPTY;
            corners.iter().for_each(|&corner| bounds.grow(corner));
            let normal = cross(sub(corners[1], corners[0]), sub(corners[2], corners[0]));
            let near = |other: &Bounds| (0..3).all(|axis| bounds.min[axis] <= other.max[axis] && bounds.max[axis] >= other.min[axis]);
            let mut rest = vec![corners];
            if normal[1].abs() <= 0.7 * dot(normal, normal).sqrt() {
                for (stage, _, block) in blocks.iter().filter(|(_, other, _)| near(other)) {
                    let mut outside = Vec::new();
                    for triangle in rest {
                        let (within, beyond) = cut(triangle, block);
                        for part in within { add(part, kinds, door, *stage); }
                        outside.extend(beyond);
                    }
                    rest = outside;
                }
            }
            for part in rest { add(part, kinds, door, 0); }
        }
        let mut barriers: Vec<Triangle> = Vec::new();
        for (stage, doors) in (1..).zip(doorways) {
            for ([a, b, c], blocks) in doors.iter().flat_map(door_wall) {
                let barrier = Triangle { a, ab: sub(b, a), ac: sub(c, a), blocks, door: 0, spawn: stage };
                if !barriers.iter().any(|known| (known.a, known.ab, known.ac) == (barrier.a, barrier.ab, barrier.ac)) { barriers.push(barrier); }
            }
        }
        let mut triangles = list;
        let mut nodes = Vec::with_capacity(2 * triangles.len() / LEAF_SIZE + 1);
        if !triangles.is_empty() {
            let count = triangles.len();
            build(&mut triangles, 0, count, 0, &mut nodes);
        }
        Self { shape: Arc::new(Shape { triangles, barriers, nodes }), opened: 0, spawns: 0 }
    }

    #[inline(always)]
    fn stops(&self, triangle: &Triangle, query: Query) -> bool {
        let passable = || triangle.spawn > 0 && triangle.spawn <= self.spawns && triangle.door == 0;
        (triangle.door == 0 || triangle.door > self.opened)
            && match query {
                // A spawn area's barrier is see-through; only a checkpoint door still shut in it stops sight.
                Query::Sight => triangle.blocks.sight && !passable(),
                Query::Shot => triangle.blocks.shots,
                Query::Round => triangle.blocks.shots && !passable(),
            }
    }

    /// Where along `from` -> `to` (0 to 1) a round meets the first spawn barrier that stops it, and that barrier: it
    /// enters the spawn room, or the room is not in use yet.
    fn barrier(&self, from: Vec3, to: Vec3, query: Query) -> Option<(f32, &Triangle)> {
        if query != Query::Round || self.spawns == 0 { return None; }
        let direction = sub(to, from);
        self.shape.barriers.iter().filter_map(|barrier| {
            let (fraction, leaves) = intersect_hit(barrier, from, direction)?;
            (!leaves || barrier.spawn > self.spawns).then_some((fraction, barrier))
        }).min_by(|a, b| a.0.total_cmp(&b.0))
    }

    /// Whether a surface of the query's kind lies strictly between `from` and `to`.
    pub fn blocked(&self, from: Vec3, to: Vec3, query: Query) -> bool {
        if self.barrier(from, to, query).is_some() { return true; }
        if self.shape.nodes.is_empty() { return false; }
        let direction = sub(to, from);
        let inverse = direction.map(|d| 1. / d);
        let mut stack = [0u32; MAX_DEPTH + 2];
        let mut depth = 1;
        while depth > 0 {
            depth -= 1;
            let index = stack[depth];
            let node = &self.shape.nodes[index as usize];
            if node.bounds.enter(from, inverse).is_none() { continue; }
            if node.count > 0 {
                let triangles = &self.shape.triangles[node.start as usize..(node.start + node.count) as usize];
                let applies = |t: &&Triangle| self.stops(t, query);
                if triangles.iter().filter(applies).any(|t| intersect(t, from, direction)) { return true; }
                continue;
            }
            // The first child follows its parent; the second is at `start`.
            stack[depth] = index + 1;
            stack[depth + 1] = node.start;
            depth += 2;
        }
        false
    }

    /// Whether a solid wall lies between `from` and `to` that no soldier gets through. What stops only sight or only
    /// rounds does not count (cloth, a spawn area's barrier), nor do panes, whose glass may be gone, and doors.
    pub fn walled(&self, from: Vec3, to: Vec3) -> bool {
        let open = Self { opened: u8::MAX, spawns: u8::MAX, ..self.clone() };
        open.blocked_beyond_panes(from, to, Query::Sight) && open.blocked_beyond_panes(from, to, Query::Shot)
    }

    /// `blocked`, except that panes do not count: slabs thinner than `PANE` that the segment enters and leaves.
    /// The bake keeps glass as solid cover, which clients see and shoot through (Skell Complex's windows are
    /// 6 cm slabs); sight and hit checks must agree with them, while thrown devices still bounce off glass.
    pub fn blocked_beyond_panes(&self, from: Vec3, to: Vec3, query: Query) -> bool {
        if self.barrier(from, to, query).is_some() { return true; }
        if self.shape.nodes.is_empty() { return false; }
        let direction = sub(to, from);
        let length_sq = dot(direction, direction);
        if length_sq <= 1e-12 { return false; }
        let length = length_sq.sqrt();
        let inverse = direction.map(|d| 1. / d);

        // 1. Find the closest crossing front-to-back, pruning behind `nearest_t`.
        let mut nearest_t = 1f32;
        let mut nearest_entering = false;
        let mut found = false;
        let mut stack = [(0u32, 0f32); MAX_DEPTH + 2];
        let mut depth = 0usize;
        if let Some(t) = self.shape.nodes[0].bounds.enter_range(from, inverse, 0., 1.) {
            stack[0] = (0, t);
            depth = 1;
        }
        while depth > 0 {
            depth -= 1;
            let (index, enter_t) = stack[depth];
            if enter_t > nearest_t { continue; }
            let node = &self.shape.nodes[index as usize];
            if node.count > 0 {
                for triangle in &self.shape.triangles[node.start as usize..(node.start + node.count) as usize] {
                    let applies = self.stops(triangle, query);
                    if !applies { continue; }
                    if let Some((hit, entering)) = intersect_hit(triangle, from, direction) && hit < nearest_t {
                        nearest_t = hit;
                        nearest_entering = entering;
                        found = true;
                    }
                }
                continue;
            }
            let (left, right) = (index + 1, node.start);
            let tl = self.shape.nodes[left as usize].bounds.enter_range(from, inverse, 0., nearest_t);
            let tr = self.shape.nodes[right as usize].bounds.enter_range(from, inverse, 0., nearest_t);
            match (tl, tr) {
                (Some(tl), Some(tr)) => {
                    // Push farther child first so the nearer child is popped first.
                    if tl <= tr {
                        stack[depth] = (right, tr);
                        stack[depth + 1] = (left, tl);
                    } else {
                        stack[depth] = (left, tl);
                        stack[depth + 1] = (right, tr);
                    }
                    depth += 2;
                }
                (Some(tl), None) => { stack[depth] = (left, tl); depth += 1; }
                (None, Some(tr)) => { stack[depth] = (right, tr); depth += 1; }
                (None, None) => {}
            }
        }
        if !found { return false; }

        // 2. Check the tiny +/- PANE window around `nearest_t` for an opposite-facing partner.
        // If none exists (solid wall), the closest crossing is unpaired and blocks the ray immediately.
        let pane_t = PANE / length;
        let lo_t = (nearest_t - pane_t).max(0.);
        let hi_t = (nearest_t + pane_t).min(1.);
        let mut has_partner = false;
        let mut pstack = [0u32; MAX_DEPTH + 2];
        let mut pdepth = 0usize;
        if self.shape.nodes[0].bounds.enter_range(from, inverse, lo_t, hi_t).is_some() {
            pstack[0] = 0;
            pdepth = 1;
        }
        while pdepth > 0 {
            pdepth -= 1;
            let index = pstack[pdepth];
            let node = &self.shape.nodes[index as usize];
            if node.count > 0 {
                for triangle in &self.shape.triangles[node.start as usize..(node.start + node.count) as usize] {
                    let applies = self.stops(triangle, query);
                    if !applies { continue; }
                    if let Some((hit, entering)) = intersect_hit(triangle, from, direction)
                        && entering != nearest_entering
                        && (hit - nearest_t).abs() * length <= PANE
                    {
                        has_partner = true;
                        break;
                    }
                }
                if has_partner { break; }
                continue;
            }
            let (left, right) = (index + 1, node.start);
            if self.shape.nodes[left as usize].bounds.enter_range(from, inverse, lo_t, hi_t).is_some() {
                pstack[pdepth] = left;
                pdepth += 1;
            }
            if self.shape.nodes[right as usize].bounds.enter_range(from, inverse, lo_t, hi_t).is_some() {
                pstack[pdepth] = right;
                pdepth += 1;
            }
        }
        if !has_partner { return true; }

        // 3. The first hit is a glass pane; collect all crossings to test whether any surface behind it blocks.
        let mut crossings = Vec::new();
        pstack[0] = 0;
        pdepth = 1;
        while pdepth > 0 {
            pdepth -= 1;
            let index = pstack[pdepth];
            let node = &self.shape.nodes[index as usize];
            if node.bounds.enter(from, inverse).is_none() { continue; }
            if node.count == 0 {
                pstack[pdepth] = index + 1;
                pstack[pdepth + 1] = node.start;
                pdepth += 2;
                continue;
            }
            for triangle in &self.shape.triangles[node.start as usize..(node.start + node.count) as usize] {
                let applies = self.stops(triangle, query);
                if !applies { continue; }
                if let Some((hit, entering)) = intersect_hit(triangle, from, direction) {
                    crossings.push((hit * length, entering));
                }
            }
        }
        crossings.iter().any(|&(at, entering)| !crossings.iter().any(|&(other, enters)| enters != entering && (other - at).abs() <= PANE))
    }

    /// Nearest intersection parameter `t in (0, 1)` along `from -> to` matching `applies`,
    /// found in a single front-to-back BVH traversal.
    fn nearest_hit_t(&self, from: Vec3, to: Vec3, applies: impl Fn(&Triangle) -> bool) -> Option<f32> {
        if self.shape.nodes.is_empty() { return None; }
        let direction = sub(to, from);
        let inverse = direction.map(|d| 1. / d);
        let mut nearest = 1f32;
        let mut found = false;
        let mut stack = [(0u32, 0f32); MAX_DEPTH + 2];
        let mut depth = 0usize;
        if let Some(t) = self.shape.nodes[0].bounds.enter_range(from, inverse, 0., 1.) {
            stack[0] = (0, t);
            depth = 1;
        }
        while depth > 0 {
            depth -= 1;
            let (index, enter_t) = stack[depth];
            if enter_t > nearest { continue; }
            let node = &self.shape.nodes[index as usize];
            if node.count > 0 {
                for triangle in &self.shape.triangles[node.start as usize..(node.start + node.count) as usize] {
                    if !applies(triangle) { continue; }
                    if let Some((hit, _)) = intersect_hit(triangle, from, direction) && hit < nearest {
                        nearest = hit;
                        found = true;
                    }
                }
                continue;
            }
            let (left, right) = (index + 1, node.start);
            let tl = self.shape.nodes[left as usize].bounds.enter_range(from, inverse, 0., nearest);
            let tr = self.shape.nodes[right as usize].bounds.enter_range(from, inverse, 0., nearest);
            match (tl, tr) {
                (Some(tl), Some(tr)) => {
                    if tl <= tr {
                        stack[depth] = (right, tr);
                        stack[depth + 1] = (left, tl);
                    } else {
                        stack[depth] = (left, tl);
                        stack[depth + 1] = (right, tr);
                    }
                    depth += 2;
                }
                (Some(tl), None) => { stack[depth] = (left, tl); depth += 1; }
                (None, Some(tr)) => { stack[depth] = (right, tr); depth += 1; }
                (None, None) => {}
            }
        }
        found.then_some(nearest)
    }

    /// Locate the first blocking surface on a segment using the same material rules as sight and shots.
    pub fn impact(&self, from: Vec3, to: Vec3, query: Query) -> Option<Vec3> {
        let barrier = self.barrier(from, to, query).map(|(t, _)| t);
        let t = self.nearest_hit_t(from, to, |triangle| self.stops(triangle, query)).into_iter().chain(barrier).min_by(f32::total_cmp)?;
        Some(std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * t))
    }

    /// Where a flying device first meets a surface. Some solid walls block only sight in the baked
    /// collision (Arena's climbing wall), so a device stops at either kind.
    pub fn obstacle(&self, from: Vec3, to: Vec3) -> Option<Vec3> {
        let t = self.nearest_hit_t(from, to, |triangle| {
            (triangle.door == 0 || triangle.door > self.opened) && (triangle.blocks.sight || triangle.blocks.shots)
        })?;
        Some(std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * t))
    }

    /// [`Self::obstacle`] for an armed drone, which does not enter a spawn room either.
    pub fn flight_obstacle(&self, from: Vec3, to: Vec3) -> Option<Vec3> {
        let barrier = self.barrier(from, to, Query::Round)
            .map(|(t, _)| std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * t));
        let length = |at: &Vec3| dot(sub(*at, from), sub(*at, from));
        self.obstacle(from, to).into_iter().chain(barrier).min_by(|a, b| length(a).total_cmp(&length(b)))
    }

    /// Distances to the nearest surface (up to `reach`) along eight horizontal directions and straight up.
    pub fn probes(&self, at: Vec3, reach: f32) -> [f32; 9] {
        std::array::from_fn(|index| {
            let direction = if index == 8 { [0., 1., 0.] } else {
                let angle = index as f32 * std::f32::consts::FRAC_PI_4;
                [angle.sin(), 0., angle.cos()]
            };
            let end = std::array::from_fn(|axis| at[axis] + direction[axis] * reach);
            self.obstacle(at, end).map_or(reach, |hit| dot(sub(hit, at), sub(hit, at)).sqrt())
        })
    }

    /// The farthest distance along `from` -> `to` a body can travel without closing within `clearance` of a
    /// surface to its side or above (a probe already nearer at the start is not counted against it).
    pub fn clear_travel(&self, from: Vec3, to: Vec3, clearance: f32) -> f32 {
        let length = dot(sub(to, from), sub(to, from)).sqrt();
        let start = self.probes(from, clearance);
        let mut travelled = 0.;
        while travelled < length {
            let next = (travelled + 0.5).min(length);
            let point = std::array::from_fn(|axis| from[axis] + (to[axis] - from[axis]) * (next / length));
            let here = self.probes(point, clearance);
            if here.iter().zip(&start).any(|(now, first)| *now < clearance && *now < first - 0.01) { break; }
            travelled = next;
        }
        travelled
    }

    /// The nearest solid contact and its unit surface normal, for projectile ricochets.
    pub fn contact(&self, from: Vec3, to: Vec3, query: Query) -> Option<(Vec3, Vec3)> {
        if self.shape.nodes.is_empty() { return None; }
        let direction = sub(to, from);
        let inverse = direction.map(|v| 1. / v);
        let at = |fraction: f32, surface: &Triangle| {
            let normal = cross(surface.ab, surface.ac);
            let length = dot(normal, normal).sqrt();
            (std::array::from_fn(|i| from[i] + fraction * direction[i]), normal.map(|v| v / length))
        };
        let barrier = self.barrier(from, to, query);
        let mut nearest = barrier.map_or(1., |(fraction, _)| fraction);
        let mut contact = barrier.map(|(fraction, surface)| at(fraction, surface));
        let mut stack = [(0u32, 0f32); MAX_DEPTH + 2];
        let mut depth = 0usize;
        if let Some(t) = self.shape.nodes[0].bounds.enter_range(from, inverse, 0., 1.) {
            stack[0] = (0, t);
            depth = 1;
        }
        while depth > 0 {
            depth -= 1;
            let (index, enter_t) = stack[depth];
            if enter_t > nearest { continue; }
            let node = &self.shape.nodes[index as usize];
            if node.count > 0 {
                for triangle in &self.shape.triangles[node.start as usize..(node.start + node.count) as usize] {
                    if !self.stops(triangle, query) { continue; }
                    let Some((fraction, _)) = intersect_hit(triangle, from, direction) else { continue; };
                    if fraction >= nearest { continue; }
                    nearest = fraction;
                    contact = Some(at(fraction, triangle));
                }
                continue;
            }
            let (left, right) = (index + 1, node.start);
            let tl = self.shape.nodes[left as usize].bounds.enter_range(from, inverse, 0., nearest);
            let tr = self.shape.nodes[right as usize].bounds.enter_range(from, inverse, 0., nearest);
            match (tl, tr) {
                (Some(tl), Some(tr)) => {
                    if tl <= tr {
                        stack[depth] = (right, tr);
                        stack[depth + 1] = (left, tl);
                    } else {
                        stack[depth] = (left, tl);
                        stack[depth + 1] = (right, tr);
                    }
                    depth += 2;
                }
                (Some(tl), None) => { stack[depth] = (left, tl); depth += 1; }
                (None, Some(tr)) => { stack[depth] = (right, tr); depth += 1; }
                (None, None) => {}
            }
        }
        contact
    }
}

/// Möller–Trumbore, both faces; the segment's own end points are excluded.
#[inline(always)]
fn intersect(t: &Triangle, origin: Vec3, direction: Vec3) -> bool {
    intersect_hit(t, origin, direction).is_some()
}

/// Möller–Trumbore returning `(t, entering)` where `t in (0, 1)` and `entering` is true when entering the front face.
#[inline(always)]
fn intersect_hit(t: &Triangle, origin: Vec3, direction: Vec3) -> Option<(f32, bool)> {
    const EPSILON: f32 = 1e-9;
    let p = cross(direction, t.ac);
    let det = dot(t.ab, p);
    if det.abs() < EPSILON { return None; }
    let inverse = 1. / det;
    let s = sub(origin, t.a);
    let u = dot(s, p) * inverse;
    if !(0. ..=1.).contains(&u) { return None; }
    let q = cross(s, t.ab);
    let v = dot(direction, q) * inverse;
    if v < 0. || u + v > 1. { return None; }
    let hit = dot(t.ac, q) * inverse;
    (hit > 0. && hit < 1.).then_some((hit, det > 0.))
}

fn triangle_bounds(t: &Triangle) -> Bounds {
    let mut b = Bounds::EMPTY;
    b.grow(t.a);
    for edge in [t.ab, t.ac] { b.grow([t.a[0] + edge[0], t.a[1] + edge[1], t.a[2] + edge[2]]); }
    b
}

fn centroid(t: &Triangle) -> Vec3 {
    std::array::from_fn(|axis| t.a[axis] + (t.ab[axis] + t.ac[axis]) / 3.)
}

/// Binned surface-area split of `triangles[start..end]`; returns the node's index.
fn build(triangles: &mut [Triangle], start: usize, end: usize, level: usize, nodes: &mut Vec<Node>) -> u32 {
    let index = nodes.len() as u32;
    let mut bounds = Bounds::EMPTY;
    let mut centers = Bounds::EMPTY;
    for t in &triangles[start..end] {
        bounds.merge(&triangle_bounds(t));
        centers.grow(centroid(t));
    }
    nodes.push(Node { bounds, start: start as u32, count: (end - start) as u32 });
    if end - start <= LEAF_SIZE || level == MAX_DEPTH { return index; }
    let mut best: Option<(f32, usize, f32)> = None;
    for axis in 0..3 {
        let (lo, hi) = (centers.min[axis], centers.max[axis]);
        if hi - lo < 1e-6 { continue; }
        let scale = BINS as f32 / (hi - lo);
        let bin = |t: &Triangle| (((centroid(t)[axis] - lo) * scale) as usize).min(BINS - 1);
        let mut boxes = [Bounds::EMPTY; BINS];
        let mut counts = [0usize; BINS];
        for t in &triangles[start..end] {
            let b = bin(t);
            boxes[b].merge(&triangle_bounds(t));
            counts[b] += 1;
        }
        let mut right_area = [0f32; BINS];
        let mut right_count = [0usize; BINS];
        let (mut acc, mut n) = (Bounds::EMPTY, 0);
        for b in (1..BINS).rev() {
            acc.merge(&boxes[b]);
            n += counts[b];
            right_area[b] = acc.area();
            right_count[b] = n;
        }
        let (mut acc, mut n) = (Bounds::EMPTY, 0);
        for split in 1..BINS {
            acc.merge(&boxes[split - 1]);
            n += counts[split - 1];
            if n == 0 || right_count[split] == 0 { continue; }
            let cost = acc.area() * n as f32 + right_area[split] * right_count[split] as f32;
            if best.is_none_or(|(c, _, _)| cost < c) { best = Some((cost, axis, lo + split as f32 / scale)); }
        }
    }
    let Some((_, axis, plane)) = best else { return index; };
    let mut middle = start;
    for i in start..end {
        if centroid(&triangles[i])[axis] < plane {
            triangles.swap(i, middle);
            middle += 1;
        }
    }
    if middle == start || middle == end { return index; }
    nodes[index as usize].count = 0;
    build(triangles, start, middle, level + 1, nodes);
    let second = build(triangles, middle, end, level + 1, nodes);
    nodes[index as usize].start = second;
    index
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merging_an_empty_box_changes_nothing() {
        let mut bounds = Bounds { min: [1., 2., 3.], max: [4., 5., 6.] };
        bounds.merge(&Bounds::EMPTY);
        assert_eq!((bounds.min, bounds.max), ([1., 2., 3.], [4., 5., 6.]));
    }

    fn load_test_data() {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data");
        let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../output/server/data");
        let _ = load(if repo.join("collision").is_dir() { &repo } else { &output });
    }

    #[test]
    fn an_opened_checkpoint_door_takes_only_its_own_wall() {
        // A gate post stands inside the door's entry, which reaches past the gate itself.
        let door = CheckpointDoor { a: [2., -5.], b: [2., 5.], floor: 0., height: 3. };
        let post = [([[3., 0., 3.], [3., 3., 3.], [3., 0., 4.]], SOLID)];
        let world = Collision::with_doorways_and_checkpoints(post, &[], &[vec![door]]);
        let opened = Collision { shape: world.shape.clone(), opened: 1, spawns: 0 };
        for query in [Query::Sight, Query::Shot] {
            assert!(world.blocked([0., 1., 0.], [2.5, 1., 0.], query), "the shut door stands");
            assert!(!opened.blocked([0., 1., 0.], [2.5, 1., 0.], query), "it goes once open");
            assert!(opened.blocked([2.5, 0.5, 3.2], [3.5, 0.5, 3.2], query), "what the map holds beside it stays");
        }
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn an_opened_gate_keeps_the_map_around_it() {
        load_test_data();
        let build = crate::build::season3();
        let map = build.matchmaking.maps.iter()
            .find(|map| map.key == "times-square" && !escort_checkpoints(map).is_empty()).unwrap();
        // A bot's shot through the fence beside the second gate.
        let (from, to) = ([-482.02, 1.72, -503.02], [-499.13, 1.19, -466.61]);
        for opened in 0..=2 {
            assert!(for_map(build, map, opened).unwrap().blocked(from, to, Query::Shot), "{opened} checkpoints open");
        }
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn every_spawn_doorway_is_see_through_once_its_area_is_in_use() {
        load_test_data();
        let build = crate::build::season3();
        let (mut doorways, mut walled) = (0, Vec::new());
        for map in &build.matchmaking.maps {
            for (stage, doors) in spawn_doorways(map).iter().enumerate() {
                for door in doors {
                    let (dx, dz) = (door.b[0] - door.a[0], door.b[1] - door.a[1]);
                    let length = dx.hypot(dz);
                    let point = |part: f32, side: f32| [door.a[0] + dx * part - dz * side / length, door.floor + door.height / 2.,
                        door.a[1] + dz * part + dx * side / length];
                    let view = for_map(build, map, Openings { checkpoints: 0, spawns: stage + 1 }).unwrap();
                    doorways += 1;
                    // 0.9 m to either side: within the doorway's block.
                    if ![0.3, 0.5, 0.7].iter().any(|&part| !view.blocked(point(part, -0.9), point(part, 0.9), Query::Sight)) {
                        walled.push(format!("{} stage {stage} {door:?}", map.key));
                    }
                }
            }
        }
        assert!(doorways > 100 && walled.is_empty(), "{doorways} doorways, blocked: {walled:#?}");
    }

    /// Where the payload's path passes each checkpoint's doors, as points 2.5 m before and behind, 1.3 m up.
    fn payload_crossings() -> Vec<(&'static MatchMap, usize, Vec<(&'static CheckpointDoor, Vec3, Vec3)>)> {
        let mut crossings = Vec::new();
        for map in &crate::build::season3().matchmaking.maps {
            let Some(escort) = map.loading.as_ref().and_then(|loading| loading.escort.as_ref()) else { continue };
            for (index, checkpoint) in escort.checkpoints.iter().enumerate().filter(|(_, checkpoint)| !checkpoint.doors.is_empty()) {
                let passed = checkpoint.doors.iter().filter_map(|door| {
                    let along = [door.b[0] - door.a[0], 0., door.b[1] - door.a[1]];
                    let length = dot(along, along).sqrt();
                    let side = |p: Vec3| ((p[0] - door.a[0]) * along[2] - (p[2] - door.a[1]) * along[0]) / length;
                    escort.path.windows(2).find_map(|step| {
                        let (from, to) = (side(step[0]), side(step[1]));
                        if from * to > 0. || from == to { return None; }
                        let at = add(step[0], sub(step[1], step[0]).map(|d| d * from / (from - to)));
                        let part = ((at[0] - door.a[0]) * along[0] + (at[2] - door.a[1]) * along[2]) / (length * length);
                        let normal = [along[2] / length * 2.5, 0., -along[0] / length * 2.5];
                        let at = add(at, [0., 1.3, 0.]);
                        (0. ..=1.).contains(&part).then(|| (door, sub(at, normal), add(at, normal)))
                    })
                }).collect();
                crossings.push((map, index, passed));
            }
        }
        crossings
    }

    #[test]
    fn the_payload_passes_through_every_checkpoint_door() {
        let crossings = payload_crossings();
        assert!(crossings.len() >= 20, "{} checkpoints with doors", crossings.len());
        for (map, index, passed) in crossings {
            let doors = escort_checkpoints(map)[index].doors.len();
            assert_eq!(passed.len(), doors, "{} checkpoint {index}: a door stands beside the payload's path", map.key);
        }
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn rounds_pass_a_checkpoint_door_once_it_opens_and_not_before() {
        load_test_data();
        let mut wrong = Vec::new();
        for (map, index, passed) in payload_crossings() {
            let view = |checkpoints: usize| for_map(crate::build::season3(), map, checkpoints).unwrap();
            // Midway's second checkpoint also opens a door on the floor above the payload.
            for (_, from, to) in passed.into_iter().filter(|(door, from, _)| from[1] > door.floor) {
                if !view(index).blocked(from, to, Query::Shot) { wrong.push(format!("{} checkpoint {index} is open too early", map.key)); }
                if view(index + 1).blocked(from, to, Query::Shot) { wrong.push(format!("{} checkpoint {index} stays shut", map.key)); }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    #[test]
    fn a_spawn_doorway_passes_sight_but_not_shots_while_its_area_is_in_use() {
        // A wall at x = 2 from z = -5 to 5; its doorway is 2 m wide and 3 m high.
        let door = CheckpointDoor { a: [2.2, -1.], b: [2.2, 1.], floor: 0., height: 3. };
        let world = Collision::with_doorways(wall(2., SOLID), &[Vec::new(), vec![door]]);
        let view = |spawns: u8| Collision { shape: world.shape.clone(), opened: 0, spawns };
        let through = |view: &Collision, y: f32, z: f32, query: Query| !view.blocked([0., y, z], [4., y, z], query);
        for (y, z) in [(1., 0.), (2.9, 0.9), (0.1, -0.9)] {
            assert!(through(&view(2), y, z, Query::Sight), "soldiers see through the barrier at {y}, {z}");
            assert!(!through(&view(2), y, z, Query::Shot), "it stops rounds");
            assert!(!through(&view(1), y, z, Query::Sight) && !through(&view(0), y, z, Query::Sight), "its door is shut before");
        }
        for (y, z) in [(1., 1.1), (1., -1.1), (3.1, 0.), (4.5, 4.5), (1., -4.)] {
            assert!(!through(&view(2), y, z, Query::Sight), "the wall around it stays at {y}, {z}");
        }
        for spawns in 0..=2 {
            assert!(!view(spawns).walled([0., 1., 0.], [4., 1., 0.]), "a soldier walks out of their spawn");
            assert!(view(spawns).walled([0., 1., -4.], [4., 1., -4.]));
        }
    }

    #[test]
    fn rounds_leave_a_spawn_room_but_do_not_enter_it() {
        // The room is on the doorway's left, at x < 2; the bake shuts it in one world and leaves it empty in the other.
        let door = CheckpointDoor { a: [2., -1.], b: [2., 1.], floor: 0., height: 3. };
        let (room, street) = ([0., 1., 0.2], [4., 1., 0.2]);
        for world in [Collision::with_doorways(wall(2., SOLID), &[vec![door.clone()]]), Collision::with_doorways(wall(9., SOLID), &[vec![door]])] {
            let view = |spawns: u8| Collision { shape: world.shape.clone(), opened: 0, spawns };
            let used = view(1);
            assert!(!used.blocked(room, street, Query::Round) && !used.blocked_beyond_panes(room, street, Query::Round));
            assert!(used.contact(room, street, Query::Round).is_none());
            assert!(used.blocked(street, room, Query::Round) && used.blocked_beyond_panes(street, room, Query::Round));
            let (at, normal) = used.contact(street, room, Query::Round).expect("a blade bounces off it");
            assert!((at[0] - 2.).abs() < 0.01 && normal[0].abs() > 0.99);
            assert!(!used.blocked(street, room, Query::Sight) && !used.walled(street, room));
            assert!(used.flight_obstacle(street, room).is_some_and(|[x, ..]| (x - 2.).abs() < 0.01), "nor does a drone fly in");
        }
    }

    #[test]
    fn a_spawn_room_not_in_use_yet_is_shut_both_ways() {
        let door = CheckpointDoor { a: [2., -1.], b: [2., 1.], floor: 0., height: 3. };
        let world = Collision::with_doorways(wall(9., SOLID), &[Vec::new(), vec![door]]);
        let view = |spawns: u8| Collision { shape: world.shape.clone(), opened: 0, spawns };
        for (from, to) in [([0., 1., 0.2], [4., 1., 0.2]), ([4., 1., 0.2], [0., 1., 0.2])] {
            assert!(view(1).blocked(from, to, Query::Round));
            assert!(!view(0).blocked(from, to, Query::Round), "modes without barriers");
        }
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn rounds_pass_every_spawn_doorway_outwards_only() {
        load_test_data();
        let build = crate::build::season3();
        let maps: Vec<_> = build.matchmaking.maps.iter().filter(|map| spawn_doorways(map).iter().any(|doors| !doors.is_empty())).collect();
        let open_doorways = |map: &'static MatchMap| -> Vec<String> {
            let view = for_map(build, map, Openings { checkpoints: usize::MAX, spawns: usize::MAX }).unwrap();
            spawn_doorways(map).iter().flatten().filter(|door| {
                let (dx, dz) = (door.b[0] - door.a[0], door.b[1] - door.a[1]);
                let length = dx.hypot(dz);
                let point = |part: f32, up: f32, side: f32| [door.a[0] + dx * part - dz * side / length, door.floor + door.height * up,
                    door.a[1] + dz * part + dx * side / length];
                // Off the seam between the barrier's two triangles. Props may stand in a way out.
                let inward = [0.1, 0.5, 0.9].iter().all(|&part| [0.15, 0.4, 0.85].iter().all(|&up|
                    view.blocked_beyond_panes(point(part, up, -0.9), point(part, up, 0.9), Query::Round)));
                let outward = [0.1, 0.3, 0.5, 0.7, 0.9].iter().any(|&part| [0.4, 0.6].iter().any(|&up|
                    !view.blocked_beyond_panes(point(part, up, 0.9), point(part, up, -0.9), Query::Round)));
                !inward || !outward
            }).map(|door| format!("{} {door:?}", map.key)).collect()
        };
        let mut open = Vec::new();
        for maps in maps.chunks(4) {
            std::thread::scope(|scope| {
                let checks: Vec<_> = maps.iter().map(|&map| scope.spawn(move || open_doorways(map))).collect();
                for check in checks { open.extend(check.join().unwrap()); }
            });
        }
        assert!(maps.len() >= 10 && open.is_empty(), "{} maps, open: {open:#?}", maps.len());
    }

    const SOLID: Blocks = Blocks { sight: true, shots: true };

    fn wall(x: f32, blocks: Blocks) -> [([Vec3; 3], Blocks); 2] {
        [([[x, 0., -5.], [x, 5., -5.], [x, 0., 5.]], blocks), ([[x, 5., -5.], [x, 5., 5.], [x, 0., 5.]], blocks)]
    }

    #[test]
    fn segments_stop_at_surfaces_of_their_kind() {
        let glass = Blocks { sight: false, shots: true };
        let world = Collision::new(wall(2., glass).into_iter().chain(wall(6., SOLID)));
        let from = [0., 1., 0.];
        assert!(world.blocked(from, [3., 1., 0.], Query::Shot), "glass stops a shot");
        assert!(!world.blocked(from, [5., 1., 0.], Query::Sight), "glass does not block sight");
        assert!(world.blocked(from, [10., 1., 0.], Query::Sight), "the wall stops sight");
        assert!(!world.blocked([0., 6., 0.], [10., 6., 0.], Query::Shot), "over the walls");
        assert!(!world.blocked([3., 1., 0.], [4., 1., 0.], Query::Shot), "between the walls");
        assert!(!world.blocked(from, [6., 1., 0.], Query::Sight), "a segment ending on a surface is not blocked by it");
    }

    #[test]
    fn flying_devices_stop_at_the_nearest_surface_of_either_kind() {
        let sight_only = Blocks { sight: true, shots: false };
        let world = Collision::new(wall(4., sight_only).into_iter().chain(wall(8., SOLID)));
        let at = world.obstacle([0., 1., 0.], [10., 1., 0.]).unwrap();
        assert!((at[0] - 4.).abs() < 0.01, "the sight-only wall comes first: {at:?}");
        assert!(world.contact([0., 1., 0.], [6., 1., 0.], Query::Shot).is_none(), "shots pass it");
        assert_eq!(world.obstacle([0., 6., 0.], [10., 6., 0.]), None, "over the walls");
    }

    #[test]
    fn bodies_keep_their_clearance_from_walls_beside_and_ahead() {
        // A wall at z = 1.5 runs along the path of travel (x axis): the body must not close within 2 m of it.
        let side = [([[-20., 0., 1.5], [-20., 5., 1.5], [20., 0., 1.5]], SOLID), ([[-20., 5., 1.5], [20., 5., 1.5], [20., 0., 1.5]], SOLID)];
        let world = Collision::new(side);
        // Starting 3 m from it, drifting toward it stops where it would come within 2 m.
        let travel = world.clear_travel([0., 1., -1.5], [0., 1., 1.], 2.);
        assert!(travel < 1.2, "stopped near z = -0.5: {travel}");
        assert!((world.clear_travel([0., 1., -1.5], [10., 1., -1.5], 2.) - 10.).abs() < 0.01, "parallel travel is free");
        // Head-on at a wall at x = 6.
        let ahead = Collision::new(wall(6., SOLID));
        let travel = ahead.clear_travel([0., 1., 0.], [10., 1., 0.], 2.);
        assert!((3.5..=4.).contains(&travel), "stops 2 m short: {travel}");
    }

    #[test]
    fn collision_files_carry_quantized_vertices_and_per_triangle_flags() {
        let mut file = b"BCCOL2\0\0".to_vec();
        for value in [2f32, 0., -5., 0., 0.001, 0.001] { file.extend(value.to_le_bytes()); }
        file.extend(4u32.to_le_bytes());
        file.extend(2u32.to_le_bytes());
        for [y, z] in [[0u16, 0], [5000, 0], [5000, 10000], [0, 10000]] {
            for v in [0, y, z] { file.extend(v.to_le_bytes()); }
        }
        // Corners 0, 1, 2, 0, 2, 3 as ZigZag differences: 0, +1, +1, -2, +2, +1.
        file.extend([0, 2, 2, 3, 4, 2]);
        file.extend([2, 3]);
        let world = Collision::new(read_triangles(&file).unwrap());
        assert!(world.blocked([0., 1., -4.], [4., 1., -4.], Query::Shot), "the first triangle stops shots");
        assert!(world.blocked([0., 1., 2.], [4., 1., 2.], Query::Sight), "the second triangle also blocks sight");
        assert!(!world.blocked([0., 1., -4.], [4., 1., -4.], Query::Sight), "but not sight");
        file.pop();
        assert!(read_triangles(&file).is_err(), "truncated");
        file.push(4);
        assert!(read_triangles(&file).is_err(), "unknown flags");
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn every_baked_map_loads() {
        for build in ["season2", "season3"] {
            let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/collision").join(build);
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let world = Collision::new(read_triangles(&std::fs::read(&path).unwrap()).unwrap());
                assert!(!world.shape.nodes.is_empty(), "{}", path.display());
            }
        }
    }

    #[test]
    #[ignore = "requires the installed data packs"]
    fn dumbo_b_point_container_and_side_route_cars_block_sight_and_shots() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/collision/season3/brooklyn.bccol");
        let world = Collision::new(read_triangles(&std::fs::read(&path).unwrap()).unwrap());
        // Domination B-point shipping container walls.
        for z in [1690.0f32, 1691.5, 1693.0] {
            for y in [1.0f32, 1.5, 2.0] {
                assert!(world.blocked([1546.0, y, z], [1558.0, y, z], Query::Sight),
                    "B-point shipping container must block sight at y={y}, z={z}");
                assert!(world.blocked([1546.0, y, z], [1558.0, y, z], Query::Shot),
                    "B-point shipping container must block shots at y={y}, z={z}");
            }
        }
        // Side-route vehicles, whose collision lives in .mcompoundnode.
        for (name, x, y, z) in [
            ("taxi_west", 1509.5f32, 1.0f32, 1658.5f32),
            ("fireengine", 1530.0, 1.0, 1656.4),
            ("suv_south", 1538.1, 1.0, 1649.4),
            ("suv_north", 1538.5, 1.0, 1721.7),
            ("taxi_south", 1559.6, 1.0, 1650.7),
            ("light_truck", 1597.5, 1.0, 1633.3),
        ] {
            assert!(world.blocked([x - 4.0, y, z], [x + 4.0, y, z], Query::Sight),
                "Dumbo {name} at ({x}, {y}, {z}) must block sight");
            // Below the windows: shots pass those.
            assert!(world.blocked([x - 4.0, 0.7, z], [x + 4.0, 0.7, z], Query::Shot),
                "Dumbo {name} at ({x}, 0.7, {z}) must block shots");
        }
    }

    #[test]
    fn the_hierarchy_finds_the_same_hits_as_testing_every_triangle() {
        // A deterministic field of small triangles.
        let mut seed = 12345u32;
        let mut random = || { seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345); (seed >> 8) as f32 / (1u32 << 24) as f32 };
        let triangles: Vec<_> = (0..3000).map(|_| {
            let c = [random() * 100., random() * 20., random() * 100.];
            let p = |r: &mut dyn FnMut() -> f32| [c[0] + r() * 2. - 1., c[1] + r() * 2. - 1., c[2] + r() * 2. - 1.];
            ([p(&mut random), p(&mut random), p(&mut random)], SOLID)
        }).collect();
        let world = Collision::new(triangles.clone());
        let shape = Shape { triangles: world.shape.triangles.clone(), barriers: Vec::new(), nodes: vec![Node { bounds: world.shape.nodes[0].bounds, start: 0,
            count: world.shape.triangles.len() as u32 }] };
        let flat = Collision { shape: Arc::new(shape), opened: 0, spawns: 0 };
        for _ in 0..500 {
            let from = [random() * 100., random() * 20., random() * 100.];
            let to = [random() * 100., random() * 20., random() * 100.];
            assert_eq!(world.blocked(from, to, Query::Sight), flat.blocked(from, to, Query::Sight));
        }
    }

    #[test]
    fn sight_and_shots_pass_glass_panes_but_not_thicker_slabs() {
        // A slab across the z axis from `near` to `far`: its front faces -z, its back +z.
        let slab = |near: f32, far: f32| {
            let solid = Blocks { sight: true, shots: true };
            let front = |z: f32| [[[-2., 0., z], [-2., 3., z], [2., 0., z]], [[2., 0., z], [-2., 3., z], [2., 3., z]]];
            let back = |z: f32| front(z).map(|[a, b, c]| [a, c, b]);
            front(near).into_iter().chain(back(far)).map(move |corners| (corners, solid)).collect::<Vec<_>>()
        };
        let (from, to) = ([0., 1.5, -5.], [0., 1.5, 5.]);
        let glass = Collision::new(slab(0., 0.06));
        assert!(glass.blocked(from, to, Query::Shot), "devices still bounce off glass");
        assert!(!glass.blocked_beyond_panes(from, to, Query::Shot) && !glass.blocked_beyond_panes(from, to, Query::Sight));
        let door = Collision::new(slab(0., 0.08));
        assert!(door.blocked_beyond_panes(from, to, Query::Shot), "a spawn door's slab blocks shots");
        let shell = Collision::new(slab(0., 0.06).into_iter().take(2));
        assert!(shell.blocked_beyond_panes(from, to, Query::Sight), "a lone face is no pane");
    }

    #[test]
    fn cache_evicts_idle_maps_while_retaining_active_ones() {
        let mut cache = Cache::default();
        let make = || Collision::new([([[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]], SOLID)]).shape;
        let (a, b, c) = (make(), make(), make());
        let (ka, kb, kc) = (("s3", "a"), ("s3", "b"), ("s3", "c"));
        cache.touch_with_limit(ka, &a, 2);
        cache.touch_with_limit(kb, &b, 2);
        let weak_b = Arc::downgrade(&b);
        drop(b);
        cache.touch_with_limit(ka, &a, 2);
        cache.touch_with_limit(kc, &c, 2);
        assert_eq!(weak_b.strong_count(), 0, "idle map beyond LRU limit should be freed");
        assert!(!cache.is_loaded(kb));
        let kd = ("s3", "d");
        let d = make();
        cache.touch_with_limit(kd, &d, 2);
        assert!(cache.is_loaded(ka), "active map must stay discoverable while held by a match");
        assert!(Arc::ptr_eq(&cache.get(ka).unwrap(), &a));
    }

}



