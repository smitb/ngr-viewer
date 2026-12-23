//! Sky overlay for an image with known coordinates: own labels (`<name>.notes`), an RA/Dec grid,
//! and go-to by coordinates or label name.

use crate::view::Viewer;
use crate::wcs::{self, Wcs};
use eframe::egui::{Align2, Color32, FontId, Painter, Pos2, Rect, Stroke, Vec2};
use ngr_core::grid;
use ngr_core::notes::{self, Note};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Screen points within which the cursor picks a label.
const PICK_RADIUS: f32 = 12.0;
const LABEL_COLOR: Color32 = Color32::from_rgb(255, 210, 60);
const PULSE: Duration = Duration::from_secs(2);

/// An own label.
struct Label {
    note: Note,
    /// Position in image pixels.
    pos: Vec2,
}

pub struct Sky {
    pub wcs: Wcs,
    notes_path: PathBuf,
    labels: Vec<Label>,
    /// Labels drawn last frame (screen position, index), for picking with the cursor.
    drawn: Vec<(Pos2, usize)>,
    pulse: Option<(Vec2, Instant)>,
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

impl Sky {
    pub fn new(pack: &Path, wcs: Wcs) -> Sky {
        let notes_path = notes::sidecar(pack);
        let labels = notes::load(&notes_path)
            .into_iter()
            .filter_map(|note| {
                let (x, y) = wcs.sky_to_pix(note.ra, note.dec)?;
                Some(Label { note, pos: Vec2::new(x as f32, y as f32) })
            })
            .collect();
        Sky { wcs, notes_path, labels, drawn: vec![], pulse: None }
    }

    fn save_labels(&self) -> Option<String> {
        let saved = notes::save(&self.notes_path, self.labels.iter().map(|o| &o.note));
        saved.err().map(|e| format!("cannot save labels: {e}"))
    }

    /// Resolve a go-to query (coordinates or an own label's name) to a name, RA and Dec.
    pub fn goto(&self, query: &str) -> Option<Result<(String, f64, f64), String>> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        if let Some((ra, dec)) = wcs::parse_coords(q) {
            return Some(Ok((q.to_string(), ra, dec)));
        }
        let n = norm(q);
        Some(match self.labels.iter().find(|o| norm(&o.note.name) == n) {
            Some(o) => Ok((o.note.name.clone(), o.note.ra, o.note.dec)),
            None => Err(format!("{q}: not a label or RA/Dec")),
        })
    }

    pub fn add_label(&mut self, img: Vec2, text: &str) -> Option<String> {
        let (ra, dec) = self.wcs.pix_to_sky(img.x as f64, img.y as f64);
        self.labels.push(Label { note: Note { name: text.trim().to_string(), ra, dec }, pos: img });
        self.save_labels()
    }

    fn pick(&self, at: Pos2) -> Option<usize> {
        self.drawn
            .iter()
            .map(|&(p, i)| (p.distance(at), i))
            .filter(|(d, _)| *d <= PICK_RADIUS)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, i)| i)
    }

    /// Delete the own label under the cursor; returns a message.
    pub fn delete_label_at(&mut self, at: Pos2) -> String {
        let Some(i) = self.pick(at) else { return "no label under the cursor".into() };
        let o = self.labels.remove(i);
        self.drawn.clear();
        self.save_labels().unwrap_or(format!("deleted {}", o.note.name))
    }

    /// Name of the label under the cursor.
    pub fn hover(&self, at: Pos2) -> Option<&str> {
        self.labels.get(self.pick(at)?).map(|o| o.note.name.as_str())
    }

    pub fn pulse_at(&mut self, img: Vec2) {
        self.pulse = Some((img, Instant::now()));
    }

    pub fn draw(&mut self, painter: &Painter, view: Rect, viewer: &Viewer, labels: bool, grid: bool) {
        self.drawn.clear();
        if grid {
            self.draw_grid(painter, view, viewer);
        }
        let font = FontId::proportional(13.0);
        for (i, o) in self.labels.iter().enumerate().filter(|_| labels) {
            let s = viewer.to_screen(view, o.pos);
            if !view.expand(300.0).contains(s) {
                continue;
            }
            painter.circle_stroke(s, 5.0, Stroke::new(1.5, LABEL_COLOR));
            let g = painter.layout_no_wrap(o.note.name.clone(), font.clone(), LABEL_COLOR);
            let r = Align2::LEFT_CENTER.anchor_size(s + Vec2::new(9.0, 0.0), g.size()).expand(2.0);
            painter.rect_filled(r, 3.0, Color32::from_black_alpha(150));
            painter.galley(r.min + Vec2::splat(2.0), g, Color32::WHITE);
            self.drawn.push((s, i));
        }

        if let Some((p, t)) = self.pulse {
            let f = t.elapsed().as_secs_f32() / PULSE.as_secs_f32();
            if f < 1.0 {
                let s = viewer.to_screen(view, p);
                let c = Color32::WHITE.gamma_multiply(1.0 - f);
                painter.circle_stroke(s, 8.0 + 40.0 * f, Stroke::new(2.0, c));
                painter.ctx().request_repaint();
            } else {
                self.pulse = None;
            }
        }
    }

    fn draw_grid(&self, painter: &Painter, view: Rect, viewer: &Viewer) {
        let w = &self.wcs;
        let sky_at = |p: Pos2| {
            let i = viewer.screen_to_image(view, p);
            w.pix_to_sky(i.x as f64, i.y as f64)
        };
        let wrap = |d: f64| (d + 180.0).rem_euclid(360.0) - 180.0;
        let (ra0, dec0) = sky_at(view.center());
        let (mut ra_lo, mut ra_hi, mut dec_lo, mut dec_hi) = (0.0f64, 0.0f64, dec0, dec0);
        for k in 0..=16 {
            let t = k as f32 / 16.0;
            for p in [
                view.lerp_inside(Vec2::new(t, 0.0)),
                view.lerp_inside(Vec2::new(t, 1.0)),
                view.lerp_inside(Vec2::new(0.0, t)),
                view.lerp_inside(Vec2::new(1.0, t)),
            ] {
                let (ra, dec) = sky_at(p);
                let d = wrap(ra - ra0);
                (ra_lo, ra_hi) = (ra_lo.min(d), ra_hi.max(d));
                (dec_lo, dec_hi) = (dec_lo.min(dec), dec_hi.max(dec));
            }
        }
        // Close to a pole, or zoomed out too far for a TAN grid to make sense.
        if dec_hi - dec_lo > 30.0 || dec0.abs() > 85.0 {
            return;
        }
        let cos = dec0.to_radians().cos();
        let dec_step = grid::dec_step((dec_hi - dec_lo) * 3600.0 / 5.0);
        let ra_step = grid::ra_step((ra_hi - ra_lo) * cos * 3600.0 / 5.0 / 15.0);
        let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(170, 200, 255, 90));
        let text_color = Color32::from_rgb(170, 200, 255);
        let font = FontId::proportional(12.0);
        let inner = view.shrink(4.0);
        let to_screen = |ra: f64, dec: f64| w.sky_to_pix(ra, dec).map(|(x, y)| viewer.to_screen(view, Vec2::new(x as f32, y as f32)));

        let samples = |a: f64, b: f64| (0..=64).map(move |k| a + (b - a) * k as f64 / 64.0);
        // Lines of constant Dec, labelled where they meet the left edge.
        let step = dec_step / 3600.0;
        let mut d = (dec_lo / step).ceil() * step;
        while d <= dec_hi {
            let pts: Vec<Pos2> = samples(ra0 + ra_lo, ra0 + ra_hi).filter_map(|ra| to_screen(ra, d)).collect();
            if let Some(&p) = pts.iter().filter(|p| inner.contains(**p)).min_by(|a, b| a.x.total_cmp(&b.x)) {
                painter.text(p + Vec2::new(2.0, -2.0), Align2::LEFT_BOTTOM, grid::label(d, dec_step, false), font.clone(), text_color);
            }
            painter.line(pts, stroke);
            d += step;
        }
        // Lines of constant RA, labelled where they meet the bottom edge.
        let step = ra_step * 15.0 / 3600.0;
        let mut r = ((ra0 + ra_lo) / step).ceil() * step;
        while r <= ra0 + ra_hi {
            let pts: Vec<Pos2> = samples(dec_lo, dec_hi).filter_map(|dec| to_screen(r, dec)).collect();
            if let Some(&p) = pts.iter().filter(|p| inner.contains(**p)).max_by(|a, b| a.y.total_cmp(&b.y)) {
                let text = grid::label(r.rem_euclid(360.0) / 15.0, ra_step, true);
                painter.text(p + Vec2::new(2.0, -2.0), Align2::LEFT_BOTTOM, text, font.clone(), text_color);
            }
            painter.line(pts, stroke);
            r += step;
        }
    }
}
