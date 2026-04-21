use std::f32::consts::PI;

/// A tiny seedable pseudo-random number generator.
///
/// We need this because the project allows no external crates beyond
/// `regex`, so `rand` is off-limits. All we actually need is enough
/// randomness to break symmetry in weight initialization — a small
/// well-known integer PRNG (xorshift64, an LCG, splitmix64, …) will
/// do fine. Determinism (same seed → same sequence) matters more than
/// statistical purity, since reproducible training runs are valuable.
pub struct Rng {
  seed: u64,
  cached_next_gaussian: Option<f32>,
}

impl Rng {
  /// Create a new PRNG with the given seed. Same seed must always
  /// produce the same sequence of `next_f32` outputs.
  pub fn new(seed: u64) -> Self {
    assert!(seed != 0);
    Self { seed, cached_next_gaussian: None }
  }

  /// Return a uniformly-distributed `f32` in the half-open interval
  /// `[0.0, 1.0)`. Never returns `1.0`, never returns `NaN`.
  pub fn next_f32(&mut self) -> f32 {
    self.seed ^= self.seed << 13;
    self.seed ^= self.seed >> 7;
    self.seed ^= self.seed << 17;

    let top24 = self.seed >> 40;
    top24 as f32 / (1u64 << 24) as f32
  }

  /// Return a sample from the standard normal distribution `N(0, 1)`.
  /// Mean 0, variance 1, classic bell-curve shape. Built on top of
  /// `next_f32` via the Box-Muller transform: take two uniform samples
  /// `u1, u2` in (0, 1] and compute
  ///     z = sqrt(-2 * ln(u1)) * cos(2 * π * u2)
  /// `z` is `N(0, 1)`-distributed. The companion sin variant is also a
  /// valid sample; you can either compute and discard it, or cache it
  /// for the next call (an easy optimization, not required).
  ///
  /// Caveat: `ln(0)` is `-infinity`, so guard against `u1 == 0`. The
  /// simplest fix is to re-roll until `u1 > 0`. (`next_f32` returns
  /// values in `[0, 1)`, so `0.0` is possible but vanishingly rare.)
  pub fn next_gaussian(&mut self) -> f32 {
    if let Some(val) = self.cached_next_gaussian.take() {
      return val;
    }
    let mut u1 = self.next_f32();
    while u1 == 0.0 {
      u1 = self.next_f32();
    }
    let u2 = self.next_f32();
    let radius = (-2.0 * u1.ln()).sqrt();
    let angle = 2.0 * PI * u2;
    self.cached_next_gaussian = Some(radius * angle.sin());
    radius * angle.cos()
  }

  /// Return a uniformly-distributed `usize` in the half-open range
  /// `[low, high)`. Panics if `low >= high`.
  ///
  /// This is the primitive the training loop will use to pick a
  /// random offset into the token stream each step. Building it on
  /// top of `next_f32` keeps everything seeded by the same xorshift
  /// state, so the whole training run stays reproducible.
  pub fn next_range(&mut self, low: usize, high: usize) -> usize {
    let range_size = high - low;
    let value = self.next_f32() * range_size as f32;
    value as usize + low
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Two PRNGs seeded the same must produce the exact same sequence,
  /// and every value must land in `[0, 1)`. This is the contract
  /// everything downstream (Gaussian sampling, weight init) relies on.
  #[test]
  fn rng_is_deterministic_and_in_unit_interval() {
    let mut a = Rng::new(42);
    let mut b = Rng::new(42);
    for step in 0..32 {
      let av = a.next_f32();
      let bv = b.next_f32();
      assert_eq!(av, bv, "step {step}: same seed should yield same sequence");
      assert!(
        av >= 0.0 && av < 1.0,
        "step {step}: value {av} not in [0, 1)"
      );
    }
  }

  /// Empirical sanity check on the Gaussian sampler. Over many samples,
  /// the sample mean must be ~0 and the sample variance must be ~1 —
  /// that's what "standard normal" means. Tolerances are loose enough
  /// that a correct implementation passes comfortably and a broken one
  /// (wrong constants, missing `sqrt`, swapped sin/cos with the radius,
  /// etc.) fails clearly.
  #[test]
  fn next_gaussian_has_zero_mean_and_unit_variance() {
    let mut rng = Rng::new(12345);
    let n = 10_000;
    let samples: Vec<f32> = (0..n).map(|_| rng.next_gaussian()).collect();

    let mean: f32 = samples.iter().sum::<f32>() / n as f32;
    let variance: f32 = samples.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n as f32;

    assert!(mean.abs() < 0.05, "expected mean ~0, got {mean}");
    assert!(
      (variance - 1.0).abs() < 0.1,
      "expected variance ~1, got {variance}"
    );
  }

  /// `next_range` must (a) only return values inside `[low, high)`,
  /// (b) eventually visit every value in that range (no off-by-one
  /// missing the top or bottom), and (c) stay deterministic for a
  /// given seed. The 5..15 range is small enough that 1000 draws
  /// will hit every bucket many times over if the impl is correct.
  #[test]
  fn next_range_covers_all_values_in_range() {
    let mut rng = Rng::new(7);
    let low = 5;
    let high = 15;
    let mut seen = [false; 10];
    for _ in 0..1000 {
      let v = rng.next_range(low, high);
      assert!(v >= low && v < high, "out of range: {v}");
      seen[v - low] = true;
    }
    for (i, &hit) in seen.iter().enumerate() {
      assert!(hit, "value {} never sampled", i + low);
    }

    // Determinism: same seed → same first sample.
    let mut a = Rng::new(7);
    let mut b = Rng::new(7);
    assert_eq!(a.next_range(0, 100), b.next_range(0, 100));
  }
}
