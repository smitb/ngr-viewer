//! Builds the triangles for everything drawn over the image: text, lines, circles and panels.

use crate::dome::{RADIUS, to_direction};
use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use glam::{Vec2, Vec3, Vec4};
use std::collections::HashMap;

pub const ATLAS_SIZE: usize = 1024;
/// Pixels per em in the atlas, close to the size on the display so that text stays smooth.
const FONT_PX: f32 = 28.0;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Vertex {
    pub position: Vec3,
    pub uv: Vec2,
    pub color: [f32; 4],
}

/// sRGB bytes with alpha.
#[derive(Clone, Copy)]
pub struct Color(pub u8, pub u8, pub u8, pub u8);

impl Color {
    /// The GPU blends linear light.
    fn linear(self) -> Vec4 {
        let c = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        Vec4::new(c(self.0), c(self.1), c(self.2), self.3 as f32 / 255.0)
    }
}

/// A flat drawing surface somewhere in space.
#[derive(Clone, Copy)]
pub struct Surface {
    pub origin: Vec3,
    pub right: Vec3,
    pub up: Vec3,
}

impl Surface {
    /// Facing the centre of the dome, at `distance` metres in `direction`.
    pub fn facing(direction: Vec3, distance: f32) -> Surface {
        let forward = direction.normalize();
        // Straight up or down, any "right" will do.
        let right = forward.cross(Vec3::Y).try_normalize().unwrap_or(Vec3::X);
        Surface { origin: forward * distance, right, up: right.cross(forward) }
    }

    fn at(&self, p: Vec2) -> Vec3 {
        self.origin + self.right * p.x + self.up * p.y
    }
}

/// Where a glyph is in the atlas, and where it goes relative to the pen, in em.
struct Glyph {
    uv_min: Vec2,
    uv_max: Vec2,
    min: Vec2,
    max: Vec2,
    advance: f32,
}

pub struct FontAtlas {
    pub pixels: Vec<u8>,
    glyphs: HashMap<char, Glyph>,
}

impl FontAtlas {
    pub fn new() -> FontAtlas {
        let font = FontRef::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).expect("built-in font");
        let scale = PxScale::from(font.pt_to_px_scale(FONT_PX * 0.75).map_or(FONT_PX, |s| s.y));
        let scaled = font.as_scaled(scale);
        let mut pixels = vec![0u8; ATLAS_SIZE * ATLAS_SIZE];
        // A solid block in the corner, for shapes without texture.
        for y in 0..4 {
            pixels[y * ATLAS_SIZE..][..4].fill(255);
        }
        let mut glyphs = HashMap::new();
        let (mut x, mut y, mut row) = (8, 1, 0);
        // Latin, Latin-1, Greek (for star names) and some punctuation.
        let chars = (' '..='~').chain('\u{a1}'..='\u{17f}').chain('Α'..='ω').chain("–—‘’“”′″−×•".chars());
        for c in chars {
            let id = font.glyph_id(c);
            if id.0 == 0 {
                continue;
            }
            let mut glyph = Glyph {
                uv_min: Vec2::ZERO,
                uv_max: Vec2::ZERO,
                min: Vec2::ZERO,
                max: Vec2::ZERO,
                advance: scaled.h_advance(id) / FONT_PX,
            };
            if let Some(outline) = font.outline_glyph(id.with_scale(scale)) {
                let b = outline.px_bounds();
                let (w, h) = (b.width().ceil() as usize, b.height().ceil() as usize);
                if x + w + 2 > ATLAS_SIZE {
                    (x, y, row) = (1, y + row + 2, 0);
                }
                if y + h + 2 > ATLAS_SIZE {
                    break;
                }
                outline.draw(|gx, gy, coverage| {
                    pixels[(y + gy as usize) * ATLAS_SIZE + x + gx as usize] = (coverage * 255.0) as u8;
                });
                let texel = 1.0 / ATLAS_SIZE as f32;
                glyph.uv_min = Vec2::new(x as f32, y as f32) * texel;
                glyph.uv_max = Vec2::new((x + w) as f32, (y + h) as f32) * texel;
                glyph.min = Vec2::new(b.min.x, -(b.min.y + h as f32)) / FONT_PX;
                glyph.max = Vec2::new(b.min.x + w as f32, -b.min.y) / FONT_PX;
                x += w + 2;
                row = row.max(h);
            }
            glyphs.insert(c, glyph);
        }
        FontAtlas { pixels, glyphs }
    }

    fn glyph(&self, c: char) -> &Glyph {
        self.glyphs.get(&c).unwrap_or_else(|| &self.glyphs[&'?'])
    }

    /// Width of a line of text, in em.
    pub fn width(&self, text: &str) -> f32 {
        text.chars().map(|c| self.glyph(c).advance).sum()
    }
}

pub struct Overlay<'a> {
    pub font: &'a FontAtlas,
    pub vertices: Vec<Vertex>,
}

impl Overlay<'_> {
    fn quad(&mut self, corners: [Vec3; 4], uv: [Vec2; 4], colors: [Vec4; 4]) {
        for i in [0, 1, 2, 0, 2, 3] {
            self.vertices.push(Vertex { position: corners[i], uv: uv[i], color: colors[i].to_array() });
        }
    }

    fn solid(&mut self, corners: [Vec3; 4], colors: [Vec4; 4]) {
        self.quad(corners, [Vec2::splat(2.0 / ATLAS_SIZE as f32); 4], colors);
    }

    pub fn rect(&mut self, on: &Surface, min: Vec2, max: Vec2, color: Color) {
        let corners = [min, Vec2::new(max.x, min.y), max, Vec2::new(min.x, max.y)].map(|p| on.at(p));
        self.solid(corners, [color.linear(); 4]);
    }

    /// One line of text with its baseline starting at `at`. `size` is the em size in metres.
    pub fn text(&mut self, on: &Surface, at: Vec2, size: f32, text: &str, color: Color) {
        let font = self.font;
        let mut pen = at;
        for c in text.chars() {
            let g = font.glyph(c);
            if g.uv_max != g.uv_min {
                let (a, b) = (pen + g.min * size, pen + g.max * size);
                self.quad(
                    [a, Vec2::new(b.x, a.y), b, Vec2::new(a.x, b.y)].map(|p| on.at(p)),
                    [Vec2::new(g.uv_min.x, g.uv_max.y), g.uv_max, Vec2::new(g.uv_max.x, g.uv_min.y), g.uv_min],
                    [color.linear(); 4],
                );
            }
            pen.x += g.advance * size;
        }
    }

    /// Lines of text in a dark box whose top centre is the origin of the surface.
    pub fn text_box(&mut self, on: &Surface, size: f32, lines: &[String], color: Color) {
        let width = lines.iter().map(|l| self.font.width(l)).fold(0.0, f32::max) * size;
        let (pad, line) = (size * 0.6, size * 1.35);
        let half = width / 2.0 + pad;
        let height = lines.len() as f32 * line + 2.0 * pad - size * 0.35;
        self.rect(on, Vec2::new(-half, -height), Vec2::new(half, 0.0), Color(8, 10, 18, 215));
        for (i, l) in lines.iter().enumerate() {
            self.text(on, Vec2::new(-width / 2.0, -pad - size * 0.8 - i as f32 * line), size, l, color);
        }
    }

    /// A straight line that fades from one colour to another, turned towards `eye`.
    pub fn beam(&mut self, from: Vec3, to: Vec3, eye: Vec3, width: f32, colors: [Color; 2]) {
        let side = (to - from).cross(from - eye).normalize_or_zero() * width / 2.0;
        let [a, b] = colors.map(Color::linear);
        self.solid([from - side, from + side, to + side, to - side], [a, a, b, b]);
    }

    /// A line on the dome through points on the image plane. `width` is in radians.
    pub fn line(&mut self, points: &[Vec2], width: f32, color: Color) {
        let c = color.linear();
        for pair in points.windows(2) {
            let (a, b) = (to_direction(pair[0]), to_direction(pair[1]));
            let side = a.cross(b - a).normalize_or_zero() * width / 2.0;
            self.solid([a - side, b - side, b + side, a + side].map(|p| p * RADIUS), [c; 4]);
        }
    }

    /// A circle on the dome. `radius` and `width` are in radians.
    pub fn circle(&mut self, direction: Vec3, radius: f32, width: f32, color: Color) {
        const SEGMENTS: usize = 28;
        let on = Surface::facing(direction, RADIUS);
        let c = color.linear();
        let point =
            |i: usize, r: f32| on.at(Vec2::from_angle(i as f32 / SEGMENTS as f32 * std::f32::consts::TAU) * r * RADIUS);
        let (inner, outer) = (radius - width / 2.0, radius + width / 2.0);
        for i in 0..SEGMENTS {
            self.solid([point(i, inner), point(i, outer), point(i + 1, outer), point(i + 1, inner)], [c; 4]);
        }
    }
}
