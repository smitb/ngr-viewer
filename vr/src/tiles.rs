//! Chooses the image tiles the headset needs, decodes them on background threads and keeps track of
//! which texture layer holds which tile.

use crate::dome::{Disc, MAX_PLANE, View, magnification};
use crate::renderer::{TILE_LAYERS, TileDraw, Upload};
use glam::{DVec2, Vec2, Vec4};
use ngr_core::pack::{self, Pack, decode_tile};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Condvar, Mutex};

const TILE: usize = pack::TILE as usize;
/// Load a finer level once a texel covers more than this many display pixels.
const MAX_TEXEL: f32 = 1.2;
/// Never want more tiles than the texture can hold.
const MAX_NODES: usize = TILE_LAYERS as usize - 124;
pub const UPLOADS_PER_FRAME: usize = 24;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Key {
    level: u8,
    x: u32,
    y: u32,
}

struct Job {
    generation: u64,
    pack: Arc<Pack>,
    key: Key,
}

struct Loaded {
    generation: u64,
    key: Key,
    /// RGBA, TILE × TILE, or None if the tile is damaged.
    pixels: Option<Vec<u8>>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    busy: HashSet<(u64, Key)>,
    closed: bool,
}

struct Slot {
    layer: u32,
    last_used: u64,
}

/// A tile in the visible part of the pyramid.
struct Node {
    key: Key,
    min: Vec2,
    max: Vec2,
    /// Indices of its visible children.
    children: std::ops::Range<usize>,
}

pub struct Tiles {
    pack: Option<Arc<Pack>>,
    generation: u64,
    frame: u64,
    slots: HashMap<Key, Slot>,
    free: Vec<u32>,
    damaged: HashSet<Key>,
    shared: Arc<(Mutex<Queue>, Condvar)>,
    finished: Receiver<Loaded>,
    /// Tiles the current view needs but does not have yet.
    pub missing: usize,
}

impl Tiles {
    pub fn new() -> Tiles {
        let shared: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, finished) = channel();
        // Leave some cores to the streaming encoder and the compositor.
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get() / 2).clamp(2, 12);
        for _ in 0..threads {
            let (shared, tx) = (shared.clone(), tx.clone());
            std::thread::spawn(move || {
                while let Some(job) = next_job(&shared) {
                    let pixels = decode(&job.pack, job.key);
                    let sent = tx.send(Loaded { generation: job.generation, key: job.key, pixels });
                    shared.0.lock().unwrap().busy.remove(&(job.generation, job.key));
                    if sent.is_err() {
                        break;
                    }
                }
            });
        }
        Tiles {
            pack: None,
            generation: 0,
            frame: 0,
            slots: HashMap::new(),
            free: (0..TILE_LAYERS).collect(),
            damaged: HashSet::new(),
            shared,
            finished,
            missing: 0,
        }
    }

    pub fn open(&mut self, pack: Pack) {
        self.pack = Some(Arc::new(pack));
        self.generation += 1;
        self.free = (0..TILE_LAYERS).collect();
        self.slots.clear();
        self.damaged.clear();
    }

    /// Tiles to draw for `view`, coarse ones first, plus newly decoded ones to upload before drawing.
    /// `pixels_per_radian` is the display's resolution.
    pub fn update(&mut self, view: &View, seen: Disc, pixels_per_radian: f32) -> (Vec<TileDraw>, Vec<Upload>) {
        self.frame += 1;
        let Some(pack) = self.pack.clone() else { return (vec![], vec![]) };
        let nodes = visible(&pack, view, seen, pixels_per_radian);
        for node in &nodes {
            if let Some(slot) = self.slots.get_mut(&node.key) {
                slot.last_used = self.frame;
            }
        }
        let uploads = self.accept_finished();
        self.request(&pack, &nodes, seen);

        // Coarse tiles stand in for missing finer ones; skip those that are completely covered.
        let mut covered = vec![false; nodes.len()];
        for i in (0..nodes.len()).rev() {
            let children = nodes[i].children.clone();
            covered[i] = !children.is_empty()
                && children.into_iter().all(|c| covered[c] || self.slots.contains_key(&nodes[c].key));
        }
        let bounds = seen.bounds();
        let draws = nodes
            .iter()
            .zip(covered)
            .filter(|(_, covered)| !covered)
            .filter_map(|(node, _)| draw(node, self.slots.get(&node.key)?.layer, view, bounds))
            .collect();
        (draws, uploads)
    }

    fn accept_finished(&mut self) -> Vec<Upload> {
        let mut uploads = vec![];
        while uploads.len() < UPLOADS_PER_FRAME {
            let Ok(tile) = self.finished.try_recv() else { break };
            if tile.generation != self.generation || self.slots.contains_key(&tile.key) {
                continue;
            }
            let Some(pixels) = tile.pixels else {
                self.damaged.insert(tile.key);
                continue;
            };
            let Some(layer) = self.free.pop().or_else(|| self.evict()) else { break };
            self.slots.insert(tile.key, Slot { layer, last_used: self.frame });
            uploads.push(Upload { layer, pixels });
        }
        uploads
    }

    /// Free the least recently used layer, but never one that this frame needs.
    fn evict(&mut self) -> Option<u32> {
        let (&key, _) = self.slots.iter().filter(|(_, s)| s.last_used < self.frame).min_by_key(|(_, s)| s.last_used)?;
        self.slots.remove(&key).map(|s| s.layer)
    }

    /// Replace the job queue by what this view still needs: coarse first, then nearest to the gaze.
    fn request(&mut self, pack: &Arc<Pack>, nodes: &[Node], seen: Disc) {
        let mut wanted: Vec<_> = nodes
            .iter()
            .filter(|n| !self.slots.contains_key(&n.key) && !self.damaged.contains(&n.key))
            .map(|n| (n.key, seen.center.distance((n.min + n.max) / 2.0)))
            .collect();
        wanted.sort_by(|(a, da), (b, db)| b.level.cmp(&a.level).then(da.total_cmp(db)));
        self.missing = wanted.len();

        let (lock, changed) = &*self.shared;
        let mut queue = lock.lock().unwrap();
        queue.jobs.clear();
        for (key, _) in wanted {
            if !queue.busy.contains(&(self.generation, key)) {
                queue.jobs.push_back(Job { generation: self.generation, pack: pack.clone(), key });
            }
        }
        changed.notify_all();
    }
}

impl Drop for Tiles {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap().closed = true;
        self.shared.1.notify_all();
    }
}

fn next_job(shared: &(Mutex<Queue>, Condvar)) -> Option<Job> {
    let mut queue = shared.0.lock().unwrap();
    loop {
        if queue.closed {
            return None;
        }
        if let Some(job) = queue.jobs.pop_front() {
            queue.busy.insert((job.generation, job.key));
            return Some(job);
        }
        queue = shared.1.wait(queue).unwrap();
    }
}

fn decode(pack: &Pack, key: Key) -> Option<Vec<u8>> {
    let bytes = pack.read_tile(key.level as usize, key.x, key.y).ok()?;
    let (w, h, rgb) = decode_tile(&bytes)?;
    if w == 0 || h == 0 || w > TILE || h > TILE || rgb.len() < w * h * 3 {
        return None;
    }
    // Tiles at the image's edge are smaller; repeat their last pixels so filtering stays clean.
    let mut out = Vec::with_capacity(TILE * TILE * 4);
    for y in 0..TILE {
        let row = &rgb[y.min(h - 1) * w * 3..][..w * 3];
        for x in 0..TILE {
            let p = &row[x.min(w - 1) * 3..][..3];
            out.extend_from_slice(&[p[0], p[1], p[2], 255]);
        }
    }
    Some(out)
}

/// Extent of a tile in level-0 pixels.
fn extent(pack: &Pack, key: Key) -> (DVec2, DVec2) {
    let span = (TILE << key.level) as f64;
    let min = DVec2::new(key.x as f64, key.y as f64) * span;
    (min, (min + span).min(DVec2::new(pack.width as f64, pack.height as f64)))
}

/// Walk down the pyramid from its top, refining what is visible until it is sharp enough.
fn visible(pack: &Pack, view: &View, seen: Disc, pixels_per_radian: f32) -> Vec<Node> {
    let node = |key: Key| {
        let (a, b) = extent(pack, key);
        let (a, b) = (view.to_plane(a), view.to_plane(b));
        let (min, max) = (Vec2::new(a.x, b.y), Vec2::new(b.x, a.y));
        let distance = Vec2::ZERO.clamp(min, max).length();
        (seen.touches(min, max) && distance < MAX_PLANE).then_some(Node { key, min, max, children: 0..0 })
    };
    let top = pack.levels.len() - 1;
    let mut nodes: Vec<Node> = node(Key { level: top as u8, x: 0, y: 0 }).into_iter().collect();
    let mut i = 0;
    while i < nodes.len() {
        let Node { key, min, max, .. } = nodes[i];
        // Things look largest where they are nearest to the centre of the plane.
        let (lo, hi) = seen.bounds();
        let nearest = Vec2::ZERO.clamp(min.max(lo).min(hi), max.min(hi).max(lo));
        let texel = view.scale as f32 * (1u32 << key.level) as f32 * magnification(nearest.length());
        if key.level > 0 && texel * pixels_per_radian > MAX_TEXEL && nodes.len() + 4 <= MAX_NODES {
            let start = nodes.len();
            let level = &pack.levels[key.level as usize - 1];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let child = Key { level: key.level - 1, x: key.x * 2 + dx, y: key.y * 2 + dy };
                if child.x < level.tiles_x && child.y < level.tiles_y {
                    nodes.extend(node(child));
                }
            }
            nodes[i].children = start..nodes.len();
        }
        i += 1;
    }
    nodes
}

/// Draw only the part of the tile inside `bounds`: at high zoom, coarse tiles are enormous.
fn draw(node: &Node, layer: u32, view: &View, bounds: (Vec2, Vec2)) -> Option<TileDraw> {
    let (min, max) = (node.min.max(bounds.0), node.max.min(bounds.1));
    if min.x >= max.x || min.y >= max.y {
        return None;
    }
    let full = (view.scale * (TILE << node.key.level) as f64) as f32;
    let u = |x: f32| (x - node.min.x) / full;
    let v = |y: f32| (node.max.y - y) / full;
    // Enough cells to follow the curve of the dome.
    let cells = ((max - min).max_element() / 0.05).ceil().clamp(1.0, 48.0) as u32;
    Some(TileDraw {
        plane: Vec4::new(min.x, min.y, max.x, max.y),
        uv: Vec4::new(u(min.x), v(min.y), u(max.x), v(max.y)),
        layer,
        cells,
    })
}
