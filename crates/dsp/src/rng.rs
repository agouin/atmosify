//! Tiny deterministic RNG (fixed seeds keep renders bit-identical, DESIGN §15.4).

#[derive(Clone, Debug)]
pub struct XorShift(u64);

impl XorShift {
    pub fn new(seed: u32) -> Self {
        XorShift(0x2545_F491_4F6C_DD1D ^ (seed as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    /// Uniform in [0, 1).
    #[inline]
    pub fn uniform(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
    /// TPDF in (−1, 1) (sum of two uniforms), in units of one LSB.
    #[inline]
    pub fn tpdf(&mut self) -> f32 {
        self.uniform() - self.uniform()
    }
}
