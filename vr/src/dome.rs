//! Geometry of the dome the image is projected on.
//!
//! The flat image is first placed on a plane, scaled so that one unit is one radian at the centre of
//! the view, and then bent around the viewer with a stereographic projection. That keeps small shapes
//! undistorted everywhere, so stars stay round however far you turn your head.
//!
//! Dome space has its origin at the dome's centre, looking along -Z with Y up.

use glam::{DVec2, Vec2, Vec3};

/// Metres. Far enough to look like sky, near enough to keep a hint of depth.
pub const RADIUS: f32 = 10.0;
/// The image is cut off at this distance from the centre of the plane, 140° from the view centre.
pub const MAX_PLANE: f32 = 5.5;

pub fn to_direction(p: Vec2) -> Vec3 {
    let r2 = p.length_squared();
    Vec3::new(4.0 * p.x, 4.0 * p.y, r2 - 4.0) / (r2 + 4.0)
}

pub fn to_plane(direction: Vec3) -> Vec2 {
    let d = direction.normalize();
    // The point straight behind the viewer is infinitely far away on the plane.
    2.0 * d.truncate() / (1.0 - d.z).max(1e-4)
}

/// Apparent size, relative to the centre, of things at `distance` from the centre of the plane.
pub fn magnification(distance: f32) -> f32 {
    1.0 / (1.0 + distance * distance / 4.0)
}

/// Direction from the dome's centre to where a ray from inside the dome hits it.
pub fn hit(origin: Vec3, direction: Vec3) -> Option<Vec3> {
    let c = origin.length_squared() - RADIUS * RADIUS;
    let d = direction.normalize_or_zero();
    if c >= 0.0 || d == Vec3::ZERO {
        return None;
    }
    let b = origin.dot(d);
    Some((origin + d * (-b + (b * b - c).sqrt())) / RADIUS)
}

/// A disc on the plane. A stereographic projection turns circles into circles, so the round patch of
/// dome that the headset can see is exactly such a disc.
#[derive(Clone, Copy, Debug)]
pub struct Disc {
    pub center: Vec2,
    pub radius: f32,
}

impl Disc {
    /// Everything within `angle` of `direction`. Looking backwards, this is the whole plane.
    pub fn around(direction: Vec3, angle: f32) -> Disc {
        let everything = Disc { center: Vec2::ZERO, radius: MAX_PLANE };
        let d = direction.normalize();
        let theta = (-d.z).clamp(-1.0, 1.0).acos();
        if theta + angle > 2.8 {
            return everything;
        }
        let far = 2.0 * ((theta + angle) / 2.0).tan();
        let near = 2.0 * ((theta - angle) / 2.0).tan();
        let outward = d.truncate().normalize_or_zero();
        Disc { center: outward * (far + near) / 2.0, radius: (far - near) / 2.0 }
    }

    /// Bounding box as (min, max), limited to the part of the plane that is drawn.
    pub fn bounds(&self) -> (Vec2, Vec2) {
        let limit = Vec2::splat(MAX_PLANE);
        let r = Vec2::splat(self.radius);
        ((self.center - r).max(-limit), (self.center + r).min(limit))
    }

    pub fn touches(&self, min: Vec2, max: Vec2) -> bool {
        self.center.distance(self.center.clamp(min, max)) <= self.radius
    }
}

/// Which part of the image is shown, and how large.
#[derive(Clone, Copy, Debug)]
pub struct View {
    /// Image size in level-0 pixels.
    pub size: DVec2,
    /// Image point (level-0 pixels, y down) at the centre of the plane.
    pub center: DVec2,
    /// Plane units per level-0 pixel.
    pub scale: f64,
}

impl View {
    pub fn fit(size: DVec2) -> View {
        // About 100° wide or 80° high.
        let scale = (1.9 / size.x).min(1.45 / size.y);
        View { size, center: size / 2.0, scale }
    }

    pub fn to_plane(self, image: DVec2) -> Vec2 {
        let p = (image - self.center) * self.scale;
        Vec2::new(p.x as f32, -p.y as f32)
    }

    pub fn to_image(self, plane: Vec2) -> DVec2 {
        self.center + DVec2::new(plane.x as f64, -plane.y as f64) / self.scale
    }

    pub fn set_scale(&mut self, scale: f64) {
        let smallest = 0.3 / self.size.max_element();
        // At most, a pixel is about half a degree wide.
        self.scale = scale.clamp(smallest, 0.008);
    }

    /// Move the image so that `image` appears at `plane`, as far as the view may move.
    pub fn place(&mut self, image: DVec2, plane: Vec2) {
        let offset = DVec2::new(plane.x as f64, -plane.y as f64) / self.scale;
        self.center = (image - offset).clamp(DVec2::ZERO, self.size);
    }

    pub fn zoom_at(&mut self, plane: Vec2, factor: f64) {
        let image = self.to_image(plane);
        self.set_scale(self.scale * factor);
        self.place(image, plane);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plane_and_direction_are_inverse() {
        assert!(to_direction(Vec2::ZERO).abs_diff_eq(Vec3::NEG_Z, 1e-6));
        for p in [Vec2::new(0.3, -0.2), Vec2::new(-2.0, 1.0), Vec2::new(4.0, 3.0)] {
            let d = to_direction(p);
            assert!((d.length() - 1.0).abs() < 1e-5);
            assert!(to_plane(d).abs_diff_eq(p, 1e-3), "{p} -> {}", to_plane(d));
        }
        // Right and up on the plane are right and up for the viewer.
        assert!(to_direction(Vec2::new(0.1, 0.0)).x > 0.0 && to_direction(Vec2::new(0.0, 0.1)).y > 0.0);
    }

    #[test]
    fn disc_edge_is_the_cone_edge() {
        let axis = Vec3::new(0.5, 0.3, -0.8).normalize();
        let disc = Disc::around(axis, 0.7);
        for i in 0..12 {
            let a = i as f32 * std::f32::consts::TAU / 12.0;
            let d = to_direction(disc.center + Vec2::from_angle(a) * disc.radius);
            assert!((d.angle_between(axis) - 0.7).abs() < 1e-3);
        }
    }

    #[test]
    fn zoom_keeps_the_pointed_spot_in_place() {
        let mut v = View::fit(DVec2::new(40000.0, 30000.0));
        let at = Vec2::new(0.4, 0.2);
        let before = v.to_image(at);
        v.zoom_at(at, 20.0);
        assert!(v.to_image(at).distance(before) < 1e-3);
        assert!(v.to_plane(before).abs_diff_eq(at, 1e-5));
    }

    #[test]
    fn rays_hit_the_dome() {
        let o = Vec3::new(1.0, -0.5, 2.0);
        let d = hit(o, Vec3::X).unwrap();
        assert!((d.length() - 1.0).abs() < 1e-5);
        let along = d * RADIUS - o;
        assert!(along.x > 0.0 && along.y.abs() < 1e-4 && along.z.abs() < 1e-4);
        assert!(hit(Vec3::X * 20.0, Vec3::X).is_none());
    }
}
