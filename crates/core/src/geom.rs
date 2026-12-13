//! Geometry in ADM Cartesian (allocentric, room-relative) coordinates (DESIGN §10).
//!
//! - x ∈ [−1, 1]: left → right
//! - y ∈ [−1, 1]: back → front
//! - z ∈ [0, 1]: ear level → ceiling

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn lerp(self, o: Vec3, t: f32) -> Vec3 {
        Vec3::new(
            self.x + (o.x - self.x) * t,
            self.y + (o.y - self.y) * t,
            self.z + (o.z - self.z) * t,
        )
    }

    pub fn clamped(self) -> Vec3 {
        Vec3::new(self.x.clamp(-1.0, 1.0), self.y.clamp(-1.0, 1.0), self.z.clamp(0.0, 1.0))
    }
}

impl From<[f32; 3]> for Vec3 {
    fn from(v: [f32; 3]) -> Self {
        Vec3::new(v[0], v[1], v[2])
    }
}

/// Reference points of the azimuth → square-boundary mapping: (|azimuth°|, |x|, y).
/// 30° is the stereo speaker (front corner), 90° the side wall middle, 135° the rear corner.
const AZ_REFS: [(f32, f32, f32); 5] = [
    (0.0, 0.0, 1.0),
    (30.0, 1.0, 1.0),
    (90.0, 1.0, 0.0),
    (135.0, 1.0, -1.0),
    (180.0, 0.0, -1.0),
];

/// Map a horizontal azimuth (degrees, **positive = right**, 0 = front) onto the room square.
/// Piecewise-linear through [`AZ_REFS`], so ±30° lands exactly on the front L/R corners.
pub fn azimuth_to_xy(az_right_deg: f32) -> (f32, f32) {
    let a = az_right_deg.abs().min(180.0);
    let sign = if az_right_deg < 0.0 { -1.0 } else { 1.0 };
    for w in AZ_REFS.windows(2) {
        let (a0, x0, y0) = w[0];
        let (a1, x1, y1) = w[1];
        if a <= a1 {
            let t = (a - a0) / (a1 - a0);
            return (sign * (x0 + (x1 - x0) * t), y0 + (y1 - y0) * t);
        }
    }
    (0.0, -1.0)
}

/// Inverse of [`azimuth_to_xy`] for points inside the square (projected onto its boundary).
/// Returns degrees, positive = right.
pub fn xy_to_azimuth(x: f32, y: f32) -> f32 {
    let s = x.abs().max(y.abs());
    if s < 1e-6 {
        return 0.0;
    }
    let (ax, y) = ((x / s).abs(), y / s);
    let a = if y >= 0.999 {
        30.0 * ax
    } else if y >= 0.0 {
        30.0 + 60.0 * (1.0 - y)
    } else if y > -0.999 {
        90.0 + 45.0 * (-y)
    } else {
        135.0 + 45.0 * (1.0 - ax)
    };
    if x < 0.0 { -a } else { a }
}

/// Approximate elevation (degrees) of a Cartesian z. z = 0.7 (wall heights) ≈ 35°.
pub fn z_to_elevation(z: f32) -> f32 {
    (z.clamp(0.0, 1.0) * 50.0).min(90.0)
}

pub fn db_to_lin(db: f32) -> f32 {
    if db <= -120.0 { 0.0 } else { 10f32.powf(db / 20.0) }
}

pub fn lin_to_db(lin: f32) -> f32 {
    if lin <= 1e-12 { -240.0 } else { 20.0 * lin.log10() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn azimuth_roundtrip() {
        for az in [-170.0f32, -135.0, -110.0, -90.0, -30.0, -10.0, 0.0, 15.0, 30.0, 60.0, 110.0, 140.0] {
            let (x, y) = azimuth_to_xy(az);
            let back = xy_to_azimuth(x, y);
            assert!((back - az).abs() < 0.01, "{az} -> ({x},{y}) -> {back}");
        }
        assert_eq!(azimuth_to_xy(30.0), (1.0, 1.0));
        assert_eq!(azimuth_to_xy(-30.0), (-1.0, 1.0));
    }
}
