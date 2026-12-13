//! RBJ-cookbook biquads (f64 state) and Linkwitz–Riley helpers.

use std::f64::consts::PI;

#[derive(Clone, Copy, Debug, Default)]
pub struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn norm(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Biquad { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0, z1: 0.0, z2: 0.0 }
    }

    pub fn from_coeffs(b: [f64; 3], a: [f64; 3]) -> Self {
        Self::norm(b[0], b[1], b[2], a[0], a[1], a[2])
    }

    pub fn identity() -> Self {
        Biquad { b0: 1.0, ..Default::default() }
    }

    fn w(fs: f64, f: f64) -> (f64, f64) {
        let w0 = 2.0 * PI * (f / fs).clamp(1e-6, 0.4999);
        (w0.cos(), w0.sin())
    }

    pub fn lowpass(fs: f32, f: f32, q: f32) -> Self {
        let (c, s) = Self::w(fs as f64, f as f64);
        let alpha = s / (2.0 * q as f64);
        Self::norm((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub fn highpass(fs: f32, f: f32, q: f32) -> Self {
        let (c, s) = Self::w(fs as f64, f as f64);
        let alpha = s / (2.0 * q as f64);
        Self::norm((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub fn bandpass(fs: f32, f: f32, q: f32) -> Self {
        let (c, s) = Self::w(fs as f64, f as f64);
        let alpha = s / (2.0 * q as f64);
        Self::norm(alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * c, 1.0 - alpha)
    }

    pub fn peaking(fs: f32, f: f32, q: f32, gain_db: f32) -> Self {
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let (c, s) = Self::w(fs as f64, f as f64);
        let alpha = s / (2.0 * q as f64);
        Self::norm(1.0 + alpha * a, -2.0 * c, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * c, 1.0 - alpha / a)
    }

    pub fn low_shelf(fs: f32, f: f32, gain_db: f32) -> Self {
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let (c, s) = Self::w(fs as f64, f as f64);
        let alpha = s / 2.0 * 2f64.sqrt(); // shelf slope S = 1
        let sa = 2.0 * a.sqrt() * alpha;
        Self::norm(
            a * ((a + 1.0) - (a - 1.0) * c + sa),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - sa),
            (a + 1.0) + (a - 1.0) * c + sa,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - sa,
        )
    }

    pub fn high_shelf(fs: f32, f: f32, gain_db: f32) -> Self {
        let a = 10f64.powf(gain_db as f64 / 40.0);
        let (c, s) = Self::w(fs as f64, f as f64);
        let alpha = s / 2.0 * 2f64.sqrt();
        let sa = 2.0 * a.sqrt() * alpha;
        Self::norm(
            a * ((a + 1.0) + (a - 1.0) * c + sa),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
            a * ((a + 1.0) + (a - 1.0) * c - sa),
            (a + 1.0) - (a - 1.0) * c + sa,
            2.0 * ((a - 1.0) - (a + 1.0) * c),
            (a + 1.0) - (a - 1.0) * c - sa,
        )
    }

    #[inline]
    pub fn tick(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        self.tick(x as f64) as f32
    }

    pub fn process_buf(&mut self, buf: &mut [f32]) {
        for v in buf {
            *v = self.tick(*v as f64) as f32;
        }
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// A cascade of biquads applied in series.
#[derive(Clone, Debug, Default)]
pub struct Chain(pub Vec<Biquad>);

impl Chain {
    /// 4th-order Linkwitz–Riley high-pass (two Butterworth sections).
    pub fn lr4_highpass(fs: f32, f: f32) -> Chain {
        let q = std::f32::consts::FRAC_1_SQRT_2;
        Chain(vec![Biquad::highpass(fs, f, q), Biquad::highpass(fs, f, q)])
    }
    pub fn lr4_lowpass(fs: f32, f: f32) -> Chain {
        let q = std::f32::consts::FRAC_1_SQRT_2;
        Chain(vec![Biquad::lowpass(fs, f, q), Biquad::lowpass(fs, f, q)])
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let mut v = x as f64;
        for b in &mut self.0 {
            v = b.tick(v);
        }
        v as f32
    }
    pub fn process_buf(&mut self, buf: &mut [f32]) {
        for v in buf {
            *v = self.process(*v);
        }
    }
    pub fn push(&mut self, b: Biquad) {
        self.0.push(b);
    }
}
