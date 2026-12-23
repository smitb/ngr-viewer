//! Own labels (`<name>.notes`, written by the desktop viewer) and the RA/Dec grid.

use crate::dome::{RADIUS, View, to_direction};
use crate::overlay::{Color, Overlay, Surface};
use glam::{DVec2, Vec2};
use ngr_core::wcs::Wcs;
use ngr_core::{grid, notes};
use std::path::Path;

const LABEL_COLOR: Color = Color(255, 210, 60, 255);
const GRID_COLOR: Color = Color(170, 200, 255, 90);
const GRID_TEXT: Color = Color(170, 200, 255, 230);
/// Text size on the dome, in metres per em: about 1.2 degrees.
const TEXT: f32 = 0.21;
/// The grid covers this far from the centre of the plane, about 70 degrees.
const GRID_EXTENT: f32 = 1.4;

pub struct Label {
    pub name: String,
    /// Position in image pixels.
    pub pos: DVec2,
}

pub struct Sky {
    pub wcs: Wcs,
    pub labels: Vec<Label>,
}

impl Sky {
    pub fn new(pack: &Path, wcs: Wcs) -> Sky {
        let labels = notes::load(&notes::sidecar(pack))
            .into_iter()
            .filter_map(|note| {
                let (x, y) = wcs.sky_to_pix(note.ra, note.dec)?;
                Some(Label { name: note.name, pos: DVec2::new(x, y) })
            })
            .collect();
        Sky { wcs, labels }
    }

    pub fn draw_labels(&self, out: &mut Overlay, view: &View) {
        for label in &self.labels {
            let p = view.to_plane(label.pos);
            if p.length() > 3.0 {
                continue;
            }
            let direction = to_direction(p);
            out.circle(direction, 0.012, 0.003, LABEL_COLOR);
            let on = Surface::facing(direction, RADIUS);
            let start = Vec2::new(0.02 * RADIUS, -0.35 * TEXT);
            let width = out.font.width(&label.name) * TEXT;
            let pad = Vec2::splat(TEXT * 0.25);
            let (min, max) = (start - Vec2::Y * TEXT * 0.2, start + Vec2::new(width, TEXT * 0.8));
            out.rect(&on, min - pad, max + pad, Color(0, 0, 0, 170));
            out.text(&on, start, TEXT, &label.name, LABEL_COLOR);
        }
    }

    pub fn draw_grid(&self, out: &mut Overlay, view: &View) {
        let w = &self.wcs;
        let sky_at = |p: Vec2| {
            let i = view.to_image(p);
            w.pix_to_sky(i.x, i.y)
        };
        let wrap = |d: f64| (d + 180.0).rem_euclid(360.0) - 180.0;
        let (ra0, dec0) = sky_at(Vec2::ZERO);
        let (mut ra_lo, mut ra_hi, mut dec_lo, mut dec_hi) = (0.0f64, 0.0f64, dec0, dec0);
        for k in 0..=16 {
            let t = (k as f32 / 8.0 - 1.0) * GRID_EXTENT;
            let e = GRID_EXTENT;
            for p in [Vec2::new(t, -e), Vec2::new(t, e), Vec2::new(-e, t), Vec2::new(e, t)] {
                let (ra, dec) = sky_at(p);
                let d = wrap(ra - ra0);
                (ra_lo, ra_hi) = (ra_lo.min(d), ra_hi.max(d));
                (dec_lo, dec_hi) = (dec_lo.min(dec), dec_hi.max(dec));
            }
        }
        // Close to a pole, or zoomed out too far for a grid to make sense.
        if dec_hi - dec_lo > 30.0 || dec0.abs() > 85.0 {
            return;
        }
        let cos = dec0.to_radians().cos();
        let dec_step = grid::dec_step((dec_hi - dec_lo) * 3600.0 / 9.0);
        let ra_step = grid::ra_step((ra_hi - ra_lo) * cos * 3600.0 / 9.0 / 15.0);
        let to_plane = |ra: f64, dec: f64| w.sky_to_pix(ra, dec).map(|(x, y)| view.to_plane(DVec2::new(x, y)));
        let samples = |a: f64, b: f64| (0..=48).map(move |k| a + (b - a) * k as f64 / 48.0);

        let mut line = |points: Vec<Vec2>, text: String, off_axis: fn(Vec2) -> f32| {
            out.line(&points, 0.0018, GRID_COLOR);
            // Label the line where it passes just left of or below the centre.
            let nearest = points.iter().min_by(|a, b| off_axis(**a).total_cmp(&off_axis(**b)));
            if let Some(&p) = nearest.filter(|p| p.length() < GRID_EXTENT) {
                let on = Surface::facing(to_direction(p), RADIUS);
                out.text(&on, Vec2::splat(0.06), TEXT * 0.85, &text, GRID_TEXT);
            }
        };
        let step = dec_step / 3600.0;
        for i in (dec_lo / step).ceil() as i64..=(dec_hi / step).floor() as i64 {
            let dec = i as f64 * step;
            let points = samples(ra0 + ra_lo, ra0 + ra_hi).filter_map(|ra| to_plane(ra, dec)).collect();
            line(points, grid::label(dec, dec_step, false), |p| (p.x + 0.3).abs());
        }
        let step = ra_step * 15.0 / 3600.0;
        for i in ((ra0 + ra_lo) / step).ceil() as i64..=((ra0 + ra_hi) / step).floor() as i64 {
            let ra = i as f64 * step;
            let points = samples(dec_lo, dec_hi).filter_map(|dec| to_plane(ra, dec)).collect();
            line(points, grid::label(ra.rem_euclid(360.0) / 15.0, ra_step, true), |p| (p.y + 0.3).abs());
        }
    }
}
