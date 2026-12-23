//! The viewer itself: turns controller input into view changes, and the view into things to draw.
//! Everything here is in dome space, and nothing depends on OpenXR or Vulkan calls.

use crate::dome::{self, Disc, RADIUS, View, to_direction};
use crate::overlay::{Color, FontAtlas, Overlay, Surface, Vertex};
use crate::renderer::Scene;
use crate::sky::Sky;
use crate::tiles::Tiles;
use anyhow::{Context, Result};
use glam::{DVec2, Vec2, Vec3};
use ngr_core::pack::Pack;
use ngr_core::wcs;
use std::path::PathBuf;

const HELP: &[(&str, &str)] = &[
    ("trigger or grip", "grab and drag the image"),
    ("grab with both hands", "stretch to zoom"),
    ("right stick up / down", "zoom where you point"),
    ("left stick", "pan"),
    ("A", "go to the next label"),
    ("B", "show the whole image"),
    ("X", "toggle RA/Dec grid"),
    ("Y", "toggle labels"),
    ("right stick click", "next image"),
    ("left stick click", "centre the dome where you look"),
    ("menu", "toggle this help"),
];

const WHITE: Color = Color(255, 255, 255, 255);
const TOAST_SECONDS: f32 = 5.0;
const FADE_SECONDS: f32 = 0.25;
/// Going to a label zooms in to at least this many plane units per image pixel.
const LABEL_SCALE: f64 = 0.0008;

#[derive(Clone, Copy, Default)]
pub struct Hand {
    /// Position and pointing direction, if tracked.
    pub aim: Option<(Vec3, Vec3)>,
    pub grab: bool,
    pub stick: Vec2,
}

/// Input for one frame. The buttons are true only in the frame they are pressed.
#[derive(Clone, Copy, Default)]
pub struct Input {
    /// Left, right.
    pub hands: [Hand; 2],
    pub next_label: bool,
    pub fit: bool,
    pub grid: bool,
    pub labels: bool,
    pub next_image: bool,
    pub help: bool,
}

pub struct Head {
    pub position: Vec3,
    pub forward: Vec3,
    /// Angle from `forward` to the farthest corner of the display.
    pub half_angle: f32,
    pub pixels_per_radian: f32,
}

/// Something to do once the image has faded out. Jumping is kinder to the stomach than flying.
#[derive(Clone, Copy)]
enum Jump {
    Fit,
    To(DVec2),
    NextImage,
}

pub struct App {
    packs: Vec<PathBuf>,
    current: usize,
    view: View,
    tiles: Tiles,
    font: FontAtlas,
    sky: Option<Sky>,
    next_label: usize,
    grid: bool,
    labels: bool,
    help: bool,
    /// Where the help panel is, chosen when it opens.
    help_direction: Option<Vec3>,
    /// Message, age in seconds, and where it is.
    toast: Option<(String, f32, Option<Vec3>)>,
    /// Image point that each hand holds.
    held: [Option<DVec2>; 2],
    pointers: [Option<Vec2>; 2],
    jump: Option<Jump>,
    brightness: f32,
}

impl App {
    /// `packs` must not be empty.
    pub fn new(packs: Vec<PathBuf>, first: usize) -> Result<App> {
        let mut app = App {
            packs,
            current: first,
            view: View::fit(DVec2::ONE),
            tiles: Tiles::new(),
            font: FontAtlas::new(),
            sky: None,
            next_label: 0,
            grid: false,
            labels: true,
            help: true,
            help_direction: None,
            toast: None,
            held: [None; 2],
            pointers: [None; 2],
            jump: None,
            brightness: 0.0,
        };
        app.open(first)?;
        Ok(app)
    }

    pub fn atlas(&self) -> &[u8] {
        &self.font.pixels
    }

    pub fn missing_tiles(&self) -> usize {
        self.tiles.missing
    }

    fn say(&mut self, text: impl Into<String>) {
        let text = text.into();
        println!("{}", text.replace('\n', "  "));
        self.toast = Some((text, 0.0, None));
    }

    fn open(&mut self, index: usize) -> Result<()> {
        let path = &self.packs[index];
        let pack = Pack::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        let name = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
        let raw = path.parent().and_then(|d| d.parent()).map(|d| d.join("raw"));
        let mut text = format!("{name}  {}×{}", pack.width, pack.height);
        self.sky = match wcs::load_for(path, raw.as_slice()) {
            Ok(w) if (w.width, w.height) == (pack.width, pack.height) => {
                text += &format!("  {:.3}\"/px", w.pixel_scale_arcsec());
                Some(Sky::new(path, w))
            }
            Ok(_) => {
                text += "\nsky coordinates do not match the image size";
                None
            }
            Err(e) => {
                text += &format!("\n{e:#}");
                None
            }
        };
        self.current = index;
        self.next_label = 0;
        self.view = View::fit(DVec2::new(pack.width as f64, pack.height as f64));
        self.tiles.open(pack);
        self.say(text);
        Ok(())
    }

    pub fn update(&mut self, input: &Input, head: &Head, dt: f32) -> Scene {
        // After a hiccup, continue calmly instead of leaping ahead.
        let dt = dt.clamp(0.0, 0.1);
        self.press_buttons(input);
        self.point(input);
        self.navigate(input, dt);
        self.run_jump(dt);

        // The eyes can be away from the dome's centre, which shifts what they see of it.
        let direction = dome::hit(head.position, head.forward).unwrap_or(head.forward);
        let shift = (head.position.length() / RADIUS).min(1.0).asin();
        let seen = Disc::around(direction, head.half_angle + shift + 0.1);
        let (tiles, uploads) = self.tiles.update(&self.view, seen, head.pixels_per_radian);
        let overlay = self.draw_overlay(input, head, dt);
        Scene { tiles, uploads, overlay, brightness: self.brightness }
    }

    fn press_buttons(&mut self, input: &Input) {
        if input.help {
            self.help = !self.help;
            self.help_direction = None;
        }
        if input.grid {
            self.grid = !self.grid;
        }
        if input.labels {
            self.labels = !self.labels;
        }
        if self.sky.is_none() && (input.grid || input.labels || input.next_label) {
            self.say("this image has no sky coordinates");
        } else if input.labels {
            self.say(if self.labels { "labels shown" } else { "labels hidden" });
        } else if input.next_label {
            self.go_to_next_label();
        }
        if input.fit {
            self.jump = Some(Jump::Fit);
        }
        if input.next_image {
            if self.packs.len() > 1 {
                self.jump = Some(Jump::NextImage);
            } else {
                self.say("this is the only image");
            }
        }
    }

    fn go_to_next_label(&mut self) {
        let labels = self.sky.as_ref().map_or(&[][..], |s| &s.labels);
        if labels.is_empty() {
            return self.say("this image has no labels\nadd them in the desktop viewer with a");
        }
        let label = &labels[self.next_label % labels.len()];
        let (name, pos) = (label.name.clone(), label.pos);
        self.next_label = (self.next_label + 1) % labels.len();
        self.labels = true;
        self.jump = Some(Jump::To(pos));
        self.say(name);
    }

    /// Find where the hands point on the image plane.
    fn point(&mut self, input: &Input) {
        for (hand, pointer) in input.hands.iter().zip(&mut self.pointers) {
            let target = hand
                .aim
                .and_then(|(origin, direction)| dome::hit(origin, direction))
                .map(dome::to_plane)
                .filter(|p| p.length() < dome::MAX_PLANE);
            // Take the edge off trembling hands.
            *pointer = match (target, *pointer) {
                (Some(t), Some(p)) if t.distance(p) < 0.3 => Some(p.lerp(t, 0.4)),
                (t, _) => t,
            };
        }
    }

    fn navigate(&mut self, input: &Input, dt: f32) {
        if self.jump.is_some() {
            self.held = [None; 2];
            return;
        }
        let grabbing = [0, 1].map(|i| self.pointers[i].filter(|_| input.hands[i].grab));
        // When a hand grabs or lets go, both take hold anew of what they point at.
        if [0, 1].iter().any(|&i| grabbing[i].is_some() != self.held[i].is_some()) {
            self.held = grabbing.map(|p| p.map(|p| self.view.to_image(p)));
        }
        match (grabbing, self.held) {
            ([Some(a), Some(b)], [Some(image_a), Some(image_b)]) => {
                let apart = image_a.distance(image_b);
                if apart > 0.0 && a.distance(b) > 0.02 {
                    self.view.set_scale(a.distance(b) as f64 / apart);
                }
                self.view.place((image_a + image_b) / 2.0, (a + b) / 2.0);
            }
            ([Some(p), None], [Some(image), _]) | ([None, Some(p)], [_, Some(image)]) => self.view.place(image, p),
            _ => {
                let live = |v: f32| if v.abs() > 0.15 { v } else { 0.0 };
                let [left, right] = input.hands.map(|h| Vec2::new(live(h.stick.x), live(h.stick.y)));
                if right.y != 0.0 {
                    let at = self.pointers[1].unwrap_or(Vec2::ZERO);
                    self.view.zoom_at(at, (right.y as f64 * 1.8 * dt as f64).exp());
                }
                if left != Vec2::ZERO {
                    let image = self.view.to_image(left * 0.7 * dt);
                    self.view.place(image, Vec2::ZERO);
                }
            }
        }
    }

    fn run_jump(&mut self, dt: f32) {
        let step = dt / FADE_SECONDS;
        let Some(jump) = self.jump else {
            self.brightness = (self.brightness + step).min(1.0);
            return;
        };
        self.brightness = (self.brightness - step).max(0.0);
        if self.brightness > 0.0 {
            return;
        }
        self.jump = None;
        match jump {
            Jump::Fit => self.view = View::fit(self.view.size),
            Jump::To(image) => {
                self.view.set_scale(self.view.scale.max(LABEL_SCALE));
                self.view.place(image, Vec2::ZERO);
            }
            Jump::NextImage => {
                let next = (self.current + 1) % self.packs.len();
                if let Err(e) = self.open(next) {
                    // Skip it next time, but keep showing the current image.
                    self.packs.remove(next);
                    self.current -= usize::from(next < self.current);
                    self.say(format!("{e:#}"));
                }
            }
        }
    }

    fn draw_overlay(&mut self, input: &Input, head: &Head, dt: f32) -> Vec<Vertex> {
        let mut out = Overlay { font: &self.font, vertices: vec![] };
        if let Some(sky) = &self.sky {
            if self.grid {
                sky.draw_grid(&mut out, &self.view);
            }
            if self.labels {
                sky.draw_labels(&mut out, &self.view);
            }
        }

        for i in 0..2 {
            let (Some((origin, direction)), Some(p)) = (input.hands[i].aim, self.pointers[i]) else { continue };
            let color = if input.hands[i].grab { Color(255, 210, 60, 255) } else { Color(150, 200, 255, 230) };
            let clear = Color(color.0, color.1, color.2, 0);
            let target = to_direction(p);
            let ahead = (target * RADIUS - origin).try_normalize().unwrap_or(direction);
            out.beam(origin + ahead * 0.05, origin + ahead * 1.2, head.position, 0.004, [color, clear]);
            out.circle(target, 0.008, 0.002, color);

            // Coordinates under the right pointer.
            let image = self.view.to_image(p);
            if let Some(sky) = self.sky.as_ref().filter(|s| i == 1 && s.wcs.contains(image.x, image.y)) {
                let (ra, dec) = sky.wcs.pix_to_sky(image.x, image.y);
                let mut on = Surface::facing(target, RADIUS);
                on.origin -= on.up * 0.25;
                let text = format!("{}  {}", wcs::fmt_ra(ra), wcs::fmt_dec(dec));
                out.text_box(&on, 0.22, &[text], Color(210, 215, 225, 255));
            }
        }

        // Panels stay where you were looking when they appeared.
        let below = |angle: f32| {
            let f = head.forward;
            let (yaw, pitch) = (f.x.atan2(-f.z), f.y.clamp(-1.0, 1.0).asin());
            let pitch = (pitch - angle).clamp(-1.2, 1.2);
            Vec3::new(yaw.sin() * pitch.cos(), pitch.sin(), -yaw.cos() * pitch.cos())
        };
        let panel = |direction: Vec3, distance: f32| {
            let mut on = Surface::facing(direction, distance);
            on.origin += head.position;
            on
        };
        if self.help {
            let direction = *self.help_direction.get_or_insert_with(|| below(0.0));
            let size = 0.045;
            let mut on = panel(direction, 2.0);
            on.origin += on.up * 0.45;
            let keys = HELP.iter().map(|(k, _)| out.font.width(k)).fold(0.0, f32::max) * size;
            let texts = HELP.iter().map(|(_, t)| out.font.width(t)).fold(0.0, f32::max) * size;
            let (gap, pad, line) = (size, size, size * 1.6);
            let half = (keys + gap + texts) / 2.0;
            let height = HELP.len() as f32 * line + pad * 1.6;
            out.rect(&on, Vec2::new(-half - pad, -height), Vec2::new(half + pad, 0.0), Color(8, 10, 18, 225));
            for (row, (key, text)) in HELP.iter().enumerate() {
                let y = -pad - size * 0.8 - row as f32 * line;
                out.text(&on, Vec2::new(-half, y), size, key, WHITE);
                out.text(&on, Vec2::new(-half + keys + gap, y), size, text, Color(185, 190, 200, 255));
            }
        }
        if let Some((text, age, direction)) = &mut self.toast {
            let direction = *direction.get_or_insert_with(|| below(0.35));
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            out.text_box(&panel(direction, 1.9), 0.045, &lines, WHITE);
            *age += dt;
            if *age > TOAST_SECONDS {
                self.toast = None;
            }
        }
        out.vertices
    }
}
