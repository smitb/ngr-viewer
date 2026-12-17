//! Tile pyramid viewer: camera, visible-tile selection, texture cache and decode workers.

use crate::pack::Pack;
use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, TextureHandle, TextureOptions, Vec2};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};

/// The texture cache holds this many times the tiles the current view needs (at least `MIN_TEXTURES`).
const CACHE_FACTOR: usize = 2;
const MIN_TEXTURES: usize = 256;
const UPLOADS_PER_FRAME: usize = 48;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Key {
    level: u8,
    tx: u32,
    ty: u32,
}

struct Job {
    generation: u64,
    pack: Arc<Pack>,
    key: Key,
}

struct Loaded {
    generation: u64,
    key: Key,
    image: Option<ColorImage>,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    busy: HashSet<(u64, Key)>,
}

/// Pool of background threads that read and decode JPEG tiles.
pub struct Loader {
    shared: Arc<(Mutex<Queue>, Condvar)>,
    rx: Receiver<Loaded>,
}

impl Loader {
    pub fn new(ctx: egui::Context) -> Loader {
        let shared: Arc<(Mutex<Queue>, Condvar)> = Arc::default();
        let (tx, rx) = channel();
        let n = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 16);
        for _ in 0..n {
            let (shared, tx, ctx): (_, Sender<Loaded>, _) = (shared.clone(), tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                loop {
                    let job = {
                        let (lock, cv) = &*shared;
                        let mut q = lock.lock().unwrap();
                        loop {
                            if let Some(j) = q.jobs.pop_front() {
                                q.busy.insert((j.generation, j.key));
                                break j;
                            }
                            q = cv.wait(q).unwrap();
                        }
                    };
                    let image = decode(&job.pack, job.key);
                    let _ = tx.send(Loaded { generation: job.generation, key: job.key, image });
                    shared.0.lock().unwrap().busy.remove(&(job.generation, job.key));
                    ctx.request_repaint();
                }
            });
        }
        Loader { shared, rx }
    }
}

fn decode(pack: &Pack, k: Key) -> Option<ColorImage> {
    let bytes = pack.read_tile(k.level as usize, k.tx, k.ty).ok()?;
    let (w, h, rgb) = crate::pack::decode_tile(&bytes)?;
    Some(ColorImage::from_rgb([w, h], &rgb))
}

struct Cached {
    tex: TextureHandle,
    last_used: u64,
}

pub struct Viewer {
    pub name: String,
    pack: Arc<Pack>,
    generation: u64,
    /// Image point (level-0 pixels) at the centre of the view.
    center: Vec2,
    /// Screen points per level-0 pixel.
    scale: f32,
    fitted: bool,
    cache: HashMap<Key, Cached>,
    frame: u64,
}

impl Viewer {
    pub fn new(name: String, pack: Pack, generation: u64) -> Viewer {
        Viewer {
            name,
            pack: Arc::new(pack),
            generation,
            center: Vec2::ZERO,
            scale: 1.0,
            fitted: false,
            cache: HashMap::new(),
            frame: 0,
        }
    }

    pub fn fit(&mut self, view: Rect) {
        let (w, h) = (self.pack.width as f32, self.pack.height as f32);
        self.center = Vec2::new(w / 2.0, h / 2.0);
        self.scale = (view.width() / w).min(view.height() / h) * 0.98;
    }

    /// Zoom by `factor` keeping the image point under `anchor` fixed.
    pub fn zoom(&mut self, view: Rect, anchor: Pos2, factor: f32) {
        let max_dim = self.pack.width.max(self.pack.height) as f32;
        let new_scale = (self.scale * factor).clamp(64.0 / max_dim, 64.0);
        let d = anchor - view.center();
        let img = self.center + d / self.scale;
        self.scale = new_scale;
        self.center = img - d / self.scale;
    }

    /// Pan by a screen-space delta in points.
    pub fn pan(&mut self, delta: Vec2) {
        self.center -= delta / self.scale;
    }

    /// Screen position of an image point (level-0 pixels).
    pub fn to_screen(&self, view: Rect, p: Vec2) -> Pos2 {
        view.center() + (p - self.center) * self.scale
    }

    /// Image point (level-0 pixels) under a screen position.
    pub fn screen_to_image(&self, view: Rect, p: Pos2) -> Vec2 {
        self.center + (p - view.center()) / self.scale
    }

    /// Screen points per level-0 pixel.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Centre the view on an image point, zooming in to at least `min_scale` screen points per pixel.
    pub fn center_on(&mut self, img: Vec2, min_scale: f32) {
        self.center = img;
        self.scale = self.scale.max(min_scale);
    }

    pub fn show(&mut self, ui: &mut egui::Ui, view: Rect, loader: &Loader) {
        if !self.fitted {
            self.fit(view);
            self.fitted = true;
        }
        self.frame += 1;
        let ctx = ui.ctx().clone();

        // Accept finished tiles.
        let mut uploaded = 0;
        while uploaded < UPLOADS_PER_FRAME {
            let Ok(t) = loader.rx.try_recv() else { break };
            if t.generation != self.generation {
                continue;
            }
            if let Some(img) = t.image {
                // Full-resolution pixels stay crisp when zoomed past 1:1; coarser levels are only
                // magnified as stand-ins while finer tiles load, so they are smoothed instead.
                let opts = if t.key.level == 0 {
                    TextureOptions { magnification: egui::TextureFilter::Nearest, ..TextureOptions::LINEAR }
                } else {
                    TextureOptions::LINEAR
                };
                let tex = ctx.load_texture(format!("{:?}", t.key), img, opts);
                self.cache.insert(t.key, Cached { tex, last_used: self.frame });
                uploaded += 1;
            }
        }
        if uploaded == UPLOADS_PER_FRAME {
            ctx.request_repaint();
        }

        // Pick the pyramid level whose texels are closest to one screen pixel (0.7–1.4 px each).
        let nlev = self.pack.levels.len();
        let px_per_texel = self.scale * ctx.pixels_per_point();
        let level = ((1.0 / px_per_texel).log2().round().max(0.0) as usize).min(nlev - 1);

        let tile = self.pack.tile;
        let vis = |l: usize| -> (u32, u32, u32, u32) {
            let span = (tile << l) as f32;
            let lv = &self.pack.levels[l];
            let a = self.center + (view.min - view.center()) / self.scale;
            let b = self.center + (view.max - view.center()) / self.scale;
            let c = |v: f32, n: u32| ((v / span).floor().max(0.0) as u32).min(n - 1);
            (c(a.x, lv.tiles_x), c(a.y, lv.tiles_y), c(b.x, lv.tiles_x), c(b.y, lv.tiles_y))
        };

        // Request: the coarsest level, a coarse fallback level, then the wanted level (centre first).
        let mut want: Vec<Key> = vec![];
        let add_level = |l: usize, want: &mut Vec<Key>| {
            let (x0, y0, x1, y1) = vis(l);
            let mut ks: Vec<Key> = (y0..=y1)
                .flat_map(|ty| (x0..=x1).map(move |tx| Key { level: l as u8, tx, ty }))
                .collect();
            let cx = (x0 + x1) as f32 / 2.0;
            let cy = (y0 + y1) as f32 / 2.0;
            ks.sort_by(|a, b| {
                let d = |k: &Key| (k.tx as f32 - cx).powi(2) + (k.ty as f32 - cy).powi(2);
                d(a).total_cmp(&d(b))
            });
            want.extend(ks);
        };
        add_level(nlev - 1, &mut want);
        if level + 3 < nlev - 1 {
            add_level(level + 3, &mut want);
        }
        if level != nlev - 1 {
            add_level(level, &mut want);
        }
        {
            let (lock, cv) = &*loader.shared;
            let mut q = lock.lock().unwrap();
            q.jobs.clear();
            for k in &want {
                if let Some(c) = self.cache.get_mut(k) {
                    // Everything this view needs is protected from eviction below.
                    c.last_used = self.frame;
                } else if !q.busy.contains(&(self.generation, *k)) {
                    q.jobs.push_back(Job { generation: self.generation, pack: self.pack.clone(), key: *k });
                }
            }
            cv.notify_all();
        }
        let budget = (want.len() * CACHE_FACTOR).max(MIN_TEXTURES);

        // Draw the wanted level, falling back to cached ancestors for missing tiles.
        let painter = ui.painter_at(view);
        let (x0, y0, x1, y1) = vis(level);
        let lv = &self.pack.levels[level];
        for ty in y0..=y1 {
            for tx in x0..=x1 {
                // Tile extent in level pixels, then in level-0 pixels.
                let px0 = Vec2::new((tx * tile) as f32, (ty * tile) as f32);
                let px1 = Vec2::new(((tx + 1) * tile).min(lv.width) as f32, ((ty + 1) * tile).min(lv.height) as f32);
                let f = (1u32 << level) as f32;
                let rect = Rect::from_min_max(self.to_screen(view, px0 * f), self.to_screen(view, px1 * f));
                for up in 0..nlev - level {
                    let k = Key { level: (level + up) as u8, tx: tx >> up, ty: ty >> up };
                    if let Some(c) = self.cache.get_mut(&k) {
                        c.last_used = self.frame;
                        let d = (1u32 << up) as f32;
                        let origin = Vec2::new((k.tx * tile) as f32, (k.ty * tile) as f32);
                        let size = c.tex.resolution_vec2();
                        let uv = Rect::from_min_max(
                            ((px0 / d - origin) / size).to_pos2(),
                            ((px1 / d - origin) / size).to_pos2(),
                        );
                        painter.image(c.tex.id(), rect, uv, Color32::WHITE);
                        break;
                    }
                }
            }
        }
        // Evict least recently used textures, never ones used in this frame.
        if self.cache.len() > budget {
            let mut ages: Vec<(u64, Key)> = self.cache.iter().map(|(k, c)| (c.last_used, *k)).collect();
            ages.sort_unstable_by_key(|a| a.0);
            let excess = self.cache.len() - budget;
            for (_, k) in ages.iter().take(excess).filter(|(used, _)| *used < self.frame) {
                self.cache.remove(k);
            }
        }
    }
}
