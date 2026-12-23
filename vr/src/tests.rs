//! Runs the whole viewer without a headset: TIFF to pack to dome to pixels.

use crate::app::{App, Hand, Head, Input};
use crate::renderer::offscreen::Offscreen;
use glam::{Mat4, Quat, Vec2, Vec3};
use ngr_core::pyramid::process_file;
use openxr as xr;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const SIZE: u32 = 800;
const HALF_FOV: f32 = 0.8;

struct Stage {
    app: App,
    screen: Offscreen,
    forward: Vec3,
}

impl Stage {
    fn new(packs: Vec<PathBuf>) -> Stage {
        let app = App::new(packs, 0).unwrap();
        let screen = Offscreen::new(SIZE, app.atlas());
        Stage { app, screen, forward: Vec3::NEG_Z }
    }

    fn frame(&mut self, input: &Input, dt: f32) {
        let head = Head {
            position: Vec3::ZERO,
            forward: self.forward,
            half_angle: (HALF_FOV.tan() * 2f32.sqrt()).atan(),
            pixels_per_radian: SIZE as f32 / 2.0 / HALF_FOV.tan(),
        };
        let scene = self.app.update(input, &head, dt);
        let (angle_left, angle_right) = (-HALF_FOV, HALF_FOV);
        let projection =
            crate::projection(xr::Fovf { angle_left, angle_right, angle_up: HALF_FOV, angle_down: -HALF_FOV });
        let f = self.forward;
        let eye = Quat::from_rotation_y((-f.x).atan2(-f.z)) * Quat::from_rotation_x(f.y.asin());
        self.screen.draw(&scene, projection * Mat4::from_quat(eye.inverse()));
    }

    /// Draw until every tile is loaded and all fades are over.
    fn settle(&mut self) {
        let start = Instant::now();
        for i in 0.. {
            self.frame(&Input::default(), 0.02);
            if i > 40 && self.app.missing_tiles() == 0 {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "tiles never finished loading");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn press(&mut self, input: Input) {
        self.frame(&input, 0.0);
        self.settle();
    }

    /// Pixel at a position from -1 to 1, right and up.
    fn pixel(&self, x: f32, y: f32) -> [u8; 4] {
        let at = |v: f32| (((v + 1.0) / 2.0 * SIZE as f32) as u32).min(SIZE - 1);
        self.screen.read()[(at(-y) * SIZE + at(x)) as usize]
    }

    /// Coarse tiles are JPEG, so allow small differences.
    fn expect(&self, x: f32, y: f32, color: [u8; 3]) {
        let pixel = self.pixel(x, y);
        let close = pixel.iter().zip(color).all(|(a, b)| a.abs_diff(b) <= 3);
        assert!(close, "expected {color:?} at ({x}, {y}), got {pixel:?}");
    }

    /// Save a picture if NGR_SHOTS names a folder.
    fn shot(&self, name: &str) {
        if let Some(dir) = std::env::var_os("NGR_SHOTS") {
            let mut ppm = format!("P6 {SIZE} {SIZE} 255\n").into_bytes();
            ppm.extend(self.screen.read().iter().flat_map(|p| [p[0], p[1], p[2]]));
            std::fs::write(Path::new(&dir).join(format!("{name}.ppm")), ppm).unwrap();
        }
    }
}

/// An uncompressed RGB TIFF with one strip.
fn write_tiff(path: &Path, w: u32, h: u32, pixel: impl Fn(u32, u32) -> [u8; 3]) {
    let mut out = b"II*\0\x08\0\0\0".to_vec();
    let entries: [(u16, u16, u32, u32); 9] = [
        (256, 4, 1, w),
        (257, 4, 1, h),
        (258, 3, 3, 122),
        (259, 3, 1, 1),
        (262, 3, 1, 2),
        (273, 4, 1, 128),
        (277, 3, 1, 3),
        (278, 4, 1, h),
        (279, 4, 1, w * h * 3),
    ];
    out.extend((entries.len() as u16).to_le_bytes());
    for (tag, kind, count, value) in entries {
        out.extend(tag.to_le_bytes());
        out.extend(kind.to_le_bytes());
        out.extend(count.to_le_bytes());
        out.extend(value.to_le_bytes());
    }
    out.extend([0; 4]);
    out.extend([8, 0, 8, 0, 8, 0]);
    assert_eq!(out.len(), 128);
    for y in 0..h {
        out.extend((0..w).flat_map(|x| pixel(x, y)));
    }
    std::fs::write(path, out).unwrap();
}

#[test]
fn shows_the_image_the_right_way_up_and_zooms() {
    let dir = std::env::temp_dir().join(format!("ngr-vr-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (w, h) = (3000, 2300);
    // Red, green, blue and white quarters, with a small yellow square in the red one.
    write_tiff(&dir.join("t.tif"), w, h, |x, y| match (x < w / 2, y < h / 2) {
        (true, true) if (700..710).contains(&x) && (500..510).contains(&y) => [255, 255, 0],
        (true, true) => [200, 0, 0],
        (false, true) => [0, 200, 0],
        (true, false) => [0, 0, 200],
        (false, false) => [200, 200, 200],
    });
    let pack = dir.join("t.ngt");
    process_file(&dir.join("t.tif"), &pack, &AtomicBool::new(false), |_, _| {}).unwrap();
    // Place the sky at the image's centre: 0.1 arcsec per pixel, north up, east left.
    std::fs::write(
        dir.join("t.wcs"),
        format!("ngr-wcs 1\nsize {w} {h}\ncrpix 1500.5 1150.5\ncrval 50 -37\ncd -2.8e-5 0 0 2.8e-5\n"),
    )
    .unwrap();
    // A label on the yellow square: 795 px left of and 645 px above the centre.
    let (ra, dec) = (50.0 + 795.0 * 2.8e-5 / 36.982f64.to_radians().cos(), -37.0 + 645.0 * 2.8e-5);
    std::fs::write(dir.join("t.notes"), format!("{ra:.8}\t{dec:.8}\tYellow square\n")).unwrap();

    let mut stage = Stage::new(vec![pack]);
    stage.press(Input { help: true, ..Input::default() });
    // Long enough for the message to go away.
    for _ in 0..60 {
        stage.frame(&Input::default(), 0.1);
    }
    stage.shot("quarters");
    stage.expect(-0.3, 0.45, [200, 0, 0]);
    stage.expect(0.3, 0.3, [0, 200, 0]);
    stage.expect(-0.3, -0.3, [0, 0, 200]);
    stage.expect(0.3, -0.3, [200, 200, 200]);
    stage.expect(0.0, 0.99, [0, 0, 0]);

    // Drag the image half a radian to the right: the centre is now in the left half.
    let aim = |x: f32| Some((Vec3::ZERO, crate::dome::to_direction(Vec2::new(x, 0.2))));
    let hold =
        |x| Input { hands: [Hand::default(), Hand { aim: aim(x), grab: true, stick: Vec2::ZERO }], ..Input::default() };
    for i in 0..60 {
        stage.frame(&hold(-0.25 + (i as f32 / 40.0).min(1.0) * 0.5), 0.014);
    }
    stage.settle();
    stage.shot("dragged");
    stage.expect(0.1, 0.3, [200, 0, 0]);

    // The label takes us to the yellow square, and the zoom makes it large.
    stage.press(Input { next_label: true, ..Input::default() });
    let zoom = Input { hands: [Hand::default(), Hand { stick: Vec2::Y, ..Hand::default() }], ..Input::default() };
    for _ in 0..120 {
        stage.frame(&zoom, 0.02);
    }
    stage.press(Input { labels: true, ..Input::default() });
    for _ in 0..60 {
        stage.frame(&Input::default(), 0.1);
    }
    stage.shot("label");
    let [r, g, b, _] = stage.pixel(0.0, 0.0);
    assert!(r > 240 && g > 240 && b < 15, "expected yellow, got {r} {g} {b}");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Pictures of a real image, to look at: NGR_PACK=tiles/x.ngt NGR_SHOTS=dir cargo test -- --ignored
#[test]
#[ignore = "needs a real tile pack"]
fn tour_a_real_pack() {
    let pack = PathBuf::from(std::env::var_os("NGR_PACK").expect("set NGR_PACK"));
    let mut stage = Stage::new(vec![pack]);
    stage.settle();
    stage.shot("1-start");
    stage.press(Input { help: true, grid: true, ..Input::default() });
    let aim = Some((Vec3::new(0.2, -0.3, -0.3), Vec3::new(-0.1, 0.35, -1.0)));
    let point =
        |y| Input { hands: [Hand::default(), Hand { aim, grab: false, stick: Vec2::new(0.0, y) }], ..Input::default() };
    for _ in 0..40 {
        stage.frame(&point(0.0), 0.1);
    }
    stage.shot("2-grid");
    for (name, frames) in [("3-zoomed", 70), ("4-pixels", 100)] {
        for _ in 0..frames {
            stage.frame(&point(1.0), 0.02);
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            stage.frame(&point(0.0), 0.01);
        }
        assert_eq!(stage.app.missing_tiles(), 0);
        stage.shot(name);
    }
    stage.press(Input { fit: true, grid: true, ..Input::default() });
    stage.forward = Vec3::new(0.8, 0.3, -0.7).normalize();
    stage.settle();
    stage.shot("5-looking-aside");
}
