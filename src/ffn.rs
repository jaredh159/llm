#![allow(dead_code, unused_variables)]

use crate::tensor::Tensor;

// jared's notes: FF "turns on/of" features by expanding
// running relu, then compressing, using learned weights

#[derive(serde::Serialize, serde::Deserialize)]
pub struct FeedForward {
  // expansion layer
  pub w1: Tensor, // (learned) [d_model, d_ff]
  pub b1: Tensor, // (learned) [d_ff]
  // compression layer
  pub w2: Tensor, // (learned) [d_ff, d_model]
  pub b2: Tensor, // (learned) [d_model]
}

/// Activations stashed by `forward` and consumed by `backward`, so backward
/// no longer has to recompute them. Same pattern as `LayerNormCache`.
///
/// What goes here? Look at the recompute at the top of `backward` (the two
/// lines under the `// recomputing, could be stored/cached for perf` comment).
/// Cache exactly those two intermediates, with the same types and shapes the
/// existing backward already builds.
pub struct FfnCache {
  pre_act: Tensor,
  act: Tensor,
}

impl FeedForward {
  pub fn new(d_model: usize, d_ff: usize) -> Self {
    FeedForward {
      w1: Tensor::zeros(vec![d_model, d_ff]),
      b1: Tensor::zeros(vec![d_ff]),
      w2: Tensor::zeros(vec![d_ff, d_model]),
      b2: Tensor::zeros(vec![d_model]),
    }
  }

  /// FFN(x) = W2 · relu(W1 · x + b1) + b2
  ///
  /// in contrast to attention, FFN works on tokens INDEPENDENTLY
  ///
  /// The FFN takes each token's current vector INDEPENDENTLY,
  /// expands it to a much larger feature space where many specialized detectors fire
  /// (with the activation gating which ones contribute), then contracts that expanded
  /// representation back down to d_model to produce an additive update to the residual
  /// stream. The expansion gives the model room for many specialized FEATURES;
  /// the activation provides the nonlinearity that makes any of this expressive;
  /// the contraction assembles the firing detectors into a coherent update.
  /// Most of the model's parameters — and increasingly it is believed, it's stored
  /// knowledge — live in these weights.
  pub fn forward(&self, input: &Tensor) -> (Tensor, FfnCache) {
    // expand the input to match the larger learned "features"
    // of self.w1/2 - think of these like a larger set of
    // features the model learns, we want more than just the
    // current dims, so we expand, run relu, then compress
    //
    // W_1 is [d_model, d_ffn] (where d_ffn us usually 4* d_model)
    // W_1 is like a bank of "feature detectors"
    let expanded = input
      .matmul(&self.w1)
      // note: modern arches have moved away from adding bias here, the learned
      // weights are expressive and large enough to make this not necessary
      // so, slighlty more efficient to drop the bias
      .add_bias(&self.b1);

    // activate/deactivate "features" (this is "non-linear", e.g. not a matmul)
    // if this weren't here the associative prop of matmul would collapse the other ops
    // this is the definition of a "multi-layer-perceptron", alternating linear (matmul)
    // and non-linear (non-matmul). "linear" is also called "dense" or "fully-connected"
    let enhanced_exp = expanded.relu();

    // compress back to model dimensions
    let compressed = enhanced_exp.matmul(&self.w2).add_bias(&self.b2);
    (
      compressed,
      FfnCache { pre_act: expanded, act: enhanced_exp },
    )
  }

  /// Gradient of `FeedForward::forward` with respect to its inputs and parameters.
  ///
  /// Given the original `input` (shape `[M, d_model]`) and an upstream gradient
  /// `d_output` (shape `[M, d_model]`), walk the forward pass in reverse and
  /// return gradients for the input and all four learnable parameters.
  ///
  /// Forward (for reference):
  ///
  /// ```text
  ///     pre_act = input @ W1 + b1      // [M, d_ff]
  ///     act     = relu(pre_act)        // [M, d_ff]
  ///     output  = act @ W2 + b2        // [M, d_model]
  /// ```
  ///
  /// Backward composes the primitives from Stage 10a: `add_bias_backward`,
  /// `matmul_backward`, and `relu_backward`, each undoing one step of the
  /// forward pass in reverse order.
  ///
  /// Returns `(d_input, d_w1, d_b1, d_w2, d_b2)`, matching the shapes of
  /// `input`, `W1`, `b1`, `W2`, `b2` respectively.
  ///
  /// `_cache` is the `FfnCache` returned by the matching `forward` call —
  /// threaded through here for the signature but **not yet read** (the
  /// recompute below still runs). The next increment swaps that recompute
  /// out for `_cache`-reads and renames this to `cache`.
  pub fn backward(
    &self,
    input: &Tensor,
    d_output: &Tensor,
    cache: &FfnCache,
  ) -> (Tensor, Tensor, Tensor, Tensor, Tensor) {
    // 1. undo `+ b2` with `add_bias_backward` → d_act_w2, d_b2
    let (d_act_w2, d_b2) = Tensor::add_bias_backward(d_output);
    // 2. undo `act @ W2` with `matmul_backward` → d_act, d_w2
    let (d_act, d_w2) = Tensor::matmul_backward(&cache.act, &self.w2, &d_act_w2);
    // 3. undo `relu(pre_act)` with `relu_backward` → d_pre_act
    let d_pre_act = Tensor::relu_backward(&cache.pre_act, &d_act);
    // 4. undo `+ b1` with `add_bias_backward` → d_pre_act_w1, d_b1
    let (d_pre_act_w1, d_b1) = Tensor::add_bias_backward(&d_pre_act);
    // 5. undo `input @ W1` with `matmul_backward` → d_input, d_w1
    let (d_input, d_w1) = Tensor::matmul_backward(input, &self.w1, &d_pre_act_w1);
    (d_input, d_w1, d_b1, d_w2, d_b2)
  }
}

impl Tensor {
  /// Apply ReLU activation element-wise: max(0, x).
  pub fn relu(&self) -> Tensor {
    Tensor::new(
      self.data.iter().map(|v| f32::max(*v, 0.0)).collect(),
      self.shape.to_vec(),
    )
  }

  /// Gradient of `relu` with respect to its input.
  ///
  /// Given `y = relu(x)` and an upstream gradient `dL/dy`, returns `dL/dx`.
  ///
  /// ReLU's local derivative is element-wise:
  ///
  /// ```text
  ///     dy_i/dx_i = 1   if x_i > 0
  ///                 0   if x_i <= 0
  /// ```
  ///
  /// So by the chain rule, `dL/dx` is just `dL/dy` with every slot
  /// corresponding to a non-positive input zeroed out.
  ///
  /// - `input`:    the `x` that was fed into the original `relu` call.
  /// - `d_output`: the upstream gradient `dL/dy`. Must have the same shape as `input`.
  ///
  /// Returns `d_input` with the same shape as `input`.
  pub fn relu_backward(input: &Tensor, d_output: &Tensor) -> Tensor {
    assert!(input.shape() == d_output.shape());
    Tensor::new(
      input
        .data
        .iter()
        .zip(&d_output.data)
        .map(|(x, dy)| if *x > 0.0 { *dy } else { 0.0 })
        .collect(),
      input.shape.clone(),
    )
  }

  /// Add a 1D bias [N] to each row of a 2D tensor [M, N].
  pub fn add_bias(&self, bias: &Tensor) -> Tensor {
    assert!(self.shape.len() == 2); // self must be 2D
    assert!(bias.shape.len() == 1); // bias must be 1D
    assert!(self.dim(1) == bias.data.len()); // bias must equal num cols
    let mut out = self.clone();
    let row_len = self.dim(1);
    for row_idx in 0..self.dim(0) {
      for col_idx in 0..self.dim(1) {
        out.data[row_idx * row_len + col_idx] += bias.data[col_idx];
      }
    }
    out
  }

  /// Gradient of `add_bias` with respect to its two inputs.
  ///
  /// Given a 2D input `X` of shape `[M, N]`, a 1D bias `b` of shape `[N]`,
  /// and forward `out[i, j] = X[i, j] + b[j]`, plus an upstream gradient
  /// `dL/dout` of shape `[M, N]`, returns `(dL/dX, dL/db)`.
  ///
  /// **Gradient w.r.t. `X`** — each `out[i, j]` depends on `X[i, j]` with
  /// derivative 1, so `dL/dX = dL/dout` (identity pass-through, same as `add_backward`).
  ///
  /// **Gradient w.r.t. `b`** — this is where broadcasting shows up in the
  /// backward pass. Each `b[j]` was reused in *every* row (`M` times), so by
  /// the chain rule's sum-over-uses rule:
  ///
  /// ```text
  ///     dL/db[j] = Σ_i  dL/dout[i, j]
  /// ```
  ///
  /// In plain English: **`dL/db` is `dL/dout` summed column-wise**, collapsing
  /// shape `[M, N]` down to `[N]`. The general rule this is an instance of:
  /// *when a tensor is used in multiple places in the forward pass, its gradient
  /// is the sum of the contributions from each place.* Broadcasting is just one
  /// common way that happens.
  ///
  /// - `d_output`: the upstream gradient `dL/dout`, shape `[M, N]`.
  ///
  /// Returns `(d_input, d_bias)` with shapes `[M, N]` and `[N]`.
  pub fn add_bias_backward(d_output: &Tensor) -> (Tensor, Tensor) {
    assert!(d_output.shape.len() == 2); // must be 2D
    let num_cols = d_output.dim(1);
    let num_rows = d_output.dim(0);
    let mut data = vec![0.0; num_cols];
    for row_idx in 0..num_rows {
      for col_idx in 0..num_cols {
        data[col_idx] += d_output.get(&[row_idx, col_idx]);
      }
    }
    (d_output.clone(), Tensor::new(data, vec![d_output.dim(1)]))
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::test_utils::numerical_gradient;

  /// Build a small, fully-populated FFN with arbitrary-looking (but
  /// deterministic) weights and biases. Shapes: d_model=3, d_ff=4.
  fn fixture_ffn() -> FeedForward {
    let mut ffn = FeedForward::new(3, 4);
    ffn.w1 = Tensor::new(
      vec![
        0.1, -0.2, 0.3, 0.4, //
        -0.5, 0.6, -0.7, 0.8, //
        0.9, -1.0, 1.1, -1.2,
      ],
      vec![3, 4],
    );
    ffn.b1 = Tensor::new(vec![0.1, -0.2, 0.3, -0.4], vec![4]);
    ffn.w2 = Tensor::new(
      vec![
        0.2, -0.3, 0.4, //
        -0.5, 0.6, -0.7, //
        0.8, -0.9, 1.0, //
        -1.1, 1.2, -1.3,
      ],
      vec![4, 3],
    );
    ffn.b2 = Tensor::new(vec![0.05, -0.15, 0.25], vec![3]);
    ffn
  }

  /// First step of FFN activation caching — same shape as the LayerNorm
  /// version. Pin the cache contents so `forward` is forced to populate
  /// them; once green, the next test will force `backward` to actually
  /// read them.
  ///
  /// Two cached intermediates, both shape `[M, d_ff]`:
  ///   - `pre_act` = `input @ W1 + b1`  (the pre-ReLU activation)
  ///   - `act`     = `relu(pre_act)`    (the post-ReLU activation)
  ///
  /// Fixture mirrors `ffn_forward_with_identity_weights` so the numbers
  /// can be checked by hand: input [3, 5], W1=identity, b1=[1, -10],
  /// W2=identity, b2=zero. Then pre_act = [3+1, 5-10] = [4, -5], and
  /// act = relu([4, -5]) = [4, 0].
  #[test]
  fn forward_returns_cache_with_pre_act_and_act() {
    let mut ffn = FeedForward::new(2, 2);
    ffn.w1 = Tensor::new(vec![1.0, 0.0, 0.0, 1.0], vec![2, 2]);
    ffn.b1 = Tensor::new(vec![1.0, -10.0], vec![2]);
    ffn.w2 = Tensor::new(vec![1.0, 0.0, 0.0, 1.0], vec![2, 2]);

    let input = Tensor::new(vec![3.0, 5.0], vec![1, 2]);
    let (_output, cache) = ffn.forward(&input);

    assert_eq!(cache.pre_act.shape(), &[1, 2]);
    assert_eq!(cache.pre_act.data(), &[4.0, -5.0]);

    assert_eq!(cache.act.shape(), &[1, 2]);
    assert_eq!(cache.act.data(), &[4.0, 0.0]);
  }

  /// Drives the second half of the FFN caching swap: `backward` should stop
  /// recomputing `pre_act` / `act` from `input` (the two lines under the
  /// `// recomputing, could be stored/cached for perf` comment) and read
  /// them from the cache it was handed.
  ///
  /// Same trick as `LayerNorm::backward_reads_xhat_and_stddevs_from_cache_not_input`:
  /// build a cache from one input, then call `backward` with a *different*
  /// `input` parameter (same shape, but values chosen so the relu mask flips
  /// — `pre_act` signs disagree). If backward reads the cache, the gradients
  /// that flow through `pre_act` / `act` match the reference; if it
  /// recomputes, they differ.
  ///
  /// We assert on `d_w2`, `d_b1`, and `d_input` — these flow exclusively
  /// through the cache. We do **not** assert on `d_w1`, because the final
  /// `matmul_backward(input, &W1, …)` legitimately consumes `input` directly
  /// (independent of the recompute), so a bogus `input` will always corrupt
  /// `d_w1`. That's the same "`input` parameter is now dead weight after
  /// caching" smell as LayerNorm — the wider cleanup will eventually drop
  /// `input` from `backward` entirely and source it from the cache too.
  #[test]
  fn backward_reads_pre_act_and_act_from_cache_not_input() {
    // d_model=2, d_ff=2, identity weights so the math is hand-traceable.
    let mut ffn = FeedForward::new(2, 2);
    ffn.w1 = Tensor::new(vec![1.0, 0.0, 0.0, 1.0], vec![2, 2]);
    ffn.w2 = Tensor::new(vec![1.0, 0.0, 0.0, 1.0], vec![2, 2]);

    // real_input  → pre_act = [ 3, -2] → relu mask [1, 0]
    // bogus_input → pre_act = [-1,  4] → relu mask [0, 1]   (mask FLIPS)
    let real_input = Tensor::new(vec![3.0, -2.0], vec![1, 2]);
    let bogus_input = Tensor::new(vec![-1.0, 4.0], vec![1, 2]);
    let d_output = Tensor::new(vec![1.0, 1.0], vec![1, 2]);

    // Cache is consistent with real_input.
    let (_, cache) = ffn.forward(&real_input);

    // Reference: matched input + cache.
    let (ref_d_input, _ref_d_w1, ref_d_b1, ref_d_w2, _ref_d_b2) =
      ffn.backward(&real_input, &d_output, &cache);

    // Mismatched: cache from real_input, but `input` parameter is bogus.
    // After backward reads from the cache, `d_w2` / `d_b1` / `d_input`
    // ignore bogus_input entirely and match the reference.
    let (act_d_input, _act_d_w1, act_d_b1, act_d_w2, _act_d_b2) =
      ffn.backward(&bogus_input, &d_output, &cache);

    for (i, (a, e)) in act_d_w2.data().iter().zip(ref_d_w2.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-5,
        "d_w2[{i}]: actual={a}, expected={e} — backward must read cache.act"
      );
    }
    for (i, (a, e)) in act_d_b1.data().iter().zip(ref_d_b1.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-5,
        "d_b1[{i}]: actual={a}, expected={e} — backward must read cache.pre_act"
      );
    }
    for (i, (a, e)) in act_d_input
      .data()
      .iter()
      .zip(ref_d_input.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-5,
        "d_input[{i}]: actual={a}, expected={e} — backward must read cache.pre_act"
      );
    }
  }

  // #[test]
  fn ffn_forward_with_zeros_produces_zeros() {
    // All weights and biases are zero, so output should be all zeros
    // regardless of input. input: [2, 4], d_model=4, d_ff=8
    let ffn = FeedForward::new(4, 8);
    let input = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0], vec![2, 4]);
    let (output, _) = ffn.forward(&input);
    assert_eq!(output.shape(), &[2, 4]);
    assert_eq!(output.data(), &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
  }

  #[test]
  fn ffn_forward_with_identity_weights() {
    // d_model=2, d_ff=2 (no actual expansion, just to trace the math)
    let mut ffn = FeedForward::new(2, 2);
    // W1 = identity, b1 = [1, -10]
    ffn.w1 = Tensor::new(vec![1.0, 0.0, 0.0, 1.0], vec![2, 2]);
    ffn.b1 = Tensor::new(vec![1.0, -10.0], vec![2]);
    // W2 = identity, b2 = [0, 0]
    ffn.w2 = Tensor::new(vec![1.0, 0.0, 0.0, 1.0], vec![2, 2]);

    // input: [3, 5]  (one token, d_model=2)
    let input = Tensor::new(vec![3.0, 5.0], vec![1, 2]);
    let (output, _) = ffn.forward(&input);

    // Step by step:
    //   input × W1 = [3, 5]  (identity)
    //   + b1       = [4, -5]
    //   relu       = [4,  0]  (negative clamped)
    //   × W2       = [4,  0]  (identity)
    //   + b2       = [4,  0]
    assert_eq!(output.shape(), &[1, 2]);
    assert_eq!(output.data(), &[4.0, 0.0]);
  }

  #[test]
  fn ffn_new_creates_correct_shapes() {
    let ffn = FeedForward::new(4, 8);
    assert_eq!(ffn.w1.shape(), &[4, 8]);
    assert_eq!(ffn.b1.shape(), &[8]);
    assert_eq!(ffn.w2.shape(), &[8, 4]);
    assert_eq!(ffn.b2.shape(), &[4]);
  }

  #[test]
  fn add_bias_broadcasts_1d_to_each_row() {
    // Matrix [2, 3] + bias [3] → adds bias to every row
    let matrix = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    let bias = Tensor::new(vec![10.0, 20.0, 30.0], vec![3]);
    let result = matrix.add_bias(&bias);
    assert_eq!(result.shape(), &[2, 3]);
    assert_eq!(result.data(), &[11.0, 22.0, 33.0, 14.0, 25.0, 36.0]);
  }

  #[test]
  fn relu_clamps_negatives_to_zero() {
    let t = Tensor::new(vec![-2.0, -1.0, 0.0, 1.0, 2.0], vec![5]);
    let result = t.relu();
    assert_eq!(result.shape(), &[5]);
    assert_eq!(result.data(), &[0.0, 0.0, 0.0, 1.0, 2.0]);
  }

  #[test]
  fn add_bias_backward_passes_input_through_and_sums_bias_columns() {
    // Forward:  X  = [[ 1,  2,  3],      b  = [10, 20, 30]
    //                 [ 4,  5,  6],
    //                 [ 7,  8,  9]]
    //
    //           out = [[11, 22, 33],
    //                  [14, 25, 36],
    //                  [17, 28, 39]]      (unused — the backward doesn't need X or b)
    //
    // Pretend the upstream gradient dL/dout is:
    //
    //   d_output = [[1, 2, 3],
    //               [4, 5, 6],
    //               [7, 8, 9]]            (shape [3, 3])
    //
    // Gradient w.r.t. X is a pure pass-through (derivative 1 everywhere):
    //
    //   d_input = [[1, 2, 3],
    //              [4, 5, 6],
    //              [7, 8, 9]]            (shape [3, 3])
    //
    // Gradient w.r.t. b sums each column of d_output, because b[j] was used
    // in every row of that column during the forward pass:
    //
    //   d_bias[0] = 1 + 4 + 7 = 12
    //   d_bias[1] = 2 + 5 + 8 = 15
    //   d_bias[2] = 3 + 6 + 9 = 18
    //
    //   d_bias = [12, 15, 18]             (shape [3])
    let d_output = Tensor::new(
      vec![
        1.0, 2.0, 3.0, //
        4.0, 5.0, 6.0, //
        7.0, 8.0, 9.0,
      ],
      vec![3, 3],
    );
    let (d_input, d_bias) = Tensor::add_bias_backward(&d_output);
    assert_eq!(d_input.shape(), &[3, 3]);
    assert_eq!(
      d_input.data(),
      &[
        1.0, 2.0, 3.0, //
        4.0, 5.0, 6.0, //
        7.0, 8.0, 9.0
      ]
    );
    assert_eq!(d_bias.shape(), &[3]);
    assert_eq!(d_bias.data(), &[12.0, 15.0, 18.0]);
  }

  #[test]
  fn ffn_backward_d_input_matches_numerical_gradient() {
    // Strategy: define a scalar loss L = sum(d_output * ffn.forward(input))
    // for some fixed upstream gradient `d_output`. Then dL/d(input) computed
    // analytically by `ffn.backward` must match the numerical gradient of L
    // with respect to `input`, element by element.
    //
    // (This is the standard trick for testing any backward function: dotting
    // the output against a fixed vector collapses it to a scalar whose
    // gradient w.r.t. the input is exactly the backward function's answer.)
    let ffn = fixture_ffn();
    // input: [M=2, d_model=3] — two tokens
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, //
        -0.3, 0.7, 1.5,
      ],
      vec![2, 3],
    );
    // Arbitrary upstream gradient, shape matches forward output [2, 3]
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, //
        0.3, 1.2, -0.8,
      ],
      vec![2, 3],
    );

    let (_, cache) = ffn.forward(&input);
    let (d_input, _, _, _, _) = ffn.backward(&input, &d_output, &cache);

    let d_output_ref = &d_output;
    let ffn_ref = &ffn;
    let loss_fn = |x: &Tensor| -> f32 {
      let (y, _) = ffn_ref.forward(x);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = numerical_gradient(&input, loss_fn);

    assert_eq!(d_input.shape(), &[2, 3]);
    assert_eq!(d_input.shape(), numerical.shape());
    for (got, want) in d_input.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_input mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn ffn_backward_d_w2_matches_numerical_gradient() {
    // Same scalar-loss trick as the d_input test, but now we perturb W2
    // instead of the input. L = sum(d_output * ffn.forward(input)) as a
    // function of W2, with everything else held fixed.
    let ffn = fixture_ffn();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, //
        -0.3, 0.7, 1.5,
      ],
      vec![2, 3],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, //
        0.3, 1.2, -0.8,
      ],
      vec![2, 3],
    );

    let (_, cache) = ffn.forward(&input);
    let (_, _, _, d_w2, _) = ffn.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let ffn_ref = &ffn;
    let loss_fn = |w2: &Tensor| -> f32 {
      let mut probe = FeedForward::new(3, 4);
      probe.w1 = ffn_ref.w1.clone();
      probe.b1 = ffn_ref.b1.clone();
      probe.w2 = w2.clone();
      probe.b2 = ffn_ref.b2.clone();
      let (y, _) = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = numerical_gradient(&ffn.w2, loss_fn);

    assert_eq!(d_w2.shape(), &[4, 3]);
    assert_eq!(d_w2.shape(), numerical.shape());
    for (got, want) in d_w2.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_w2 mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn ffn_backward_d_b2_matches_numerical_gradient() {
    let ffn = fixture_ffn();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, //
        -0.3, 0.7, 1.5,
      ],
      vec![2, 3],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, //
        0.3, 1.2, -0.8,
      ],
      vec![2, 3],
    );

    let (_, cache) = ffn.forward(&input);
    let (_, _, _, _, d_b2) = ffn.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let ffn_ref = &ffn;
    let loss_fn = |b2: &Tensor| -> f32 {
      let mut probe = FeedForward::new(3, 4);
      probe.w1 = ffn_ref.w1.clone();
      probe.b1 = ffn_ref.b1.clone();
      probe.w2 = ffn_ref.w2.clone();
      probe.b2 = b2.clone();
      let (y, _) = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = numerical_gradient(&ffn.b2, loss_fn);

    assert_eq!(d_b2.shape(), &[3]);
    assert_eq!(d_b2.shape(), numerical.shape());
    for (got, want) in d_b2.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_b2 mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn ffn_backward_d_w1_matches_numerical_gradient() {
    let ffn = fixture_ffn();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, //
        -0.3, 0.7, 1.5,
      ],
      vec![2, 3],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, //
        0.3, 1.2, -0.8,
      ],
      vec![2, 3],
    );

    let (_, cache) = ffn.forward(&input);
    let (_, d_w1, _, _, _) = ffn.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let ffn_ref = &ffn;
    let loss_fn = |w1: &Tensor| -> f32 {
      let mut probe = FeedForward::new(3, 4);
      probe.w1 = w1.clone();
      probe.b1 = ffn_ref.b1.clone();
      probe.w2 = ffn_ref.w2.clone();
      probe.b2 = ffn_ref.b2.clone();
      let (y, _) = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = numerical_gradient(&ffn.w1, loss_fn);

    assert_eq!(d_w1.shape(), &[3, 4]);
    assert_eq!(d_w1.shape(), numerical.shape());
    for (got, want) in d_w1.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_w1 mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn ffn_backward_d_b1_matches_numerical_gradient() {
    let ffn = fixture_ffn();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, //
        -0.3, 0.7, 1.5,
      ],
      vec![2, 3],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, //
        0.3, 1.2, -0.8,
      ],
      vec![2, 3],
    );

    let (_, cache) = ffn.forward(&input);
    let (_, _, d_b1, _, _) = ffn.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let ffn_ref = &ffn;
    let loss_fn = |b1: &Tensor| -> f32 {
      let mut probe = FeedForward::new(3, 4);
      probe.w1 = ffn_ref.w1.clone();
      probe.b1 = b1.clone();
      probe.w2 = ffn_ref.w2.clone();
      probe.b2 = ffn_ref.b2.clone();
      let (y, _) = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = numerical_gradient(&ffn.b1, loss_fn);

    assert_eq!(d_b1.shape(), &[4]);
    assert_eq!(d_b1.shape(), numerical.shape());
    for (got, want) in d_b1.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_b1 mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn relu_backward_passes_gradient_where_input_was_positive() {
    // Original input to relu — note the mix of negative, zero, and positive values.
    //
    //   input    = [-2.0,  0.0,  0.5,  3.0]   (shape [1, 4])
    //   relu(x)  = [ 0.0,  0.0,  0.5,  3.0]
    //
    // Pretend some upstream loss gave us this gradient with respect to relu's output:
    //
    //   dL/dy    = [10.0, 20.0, 30.0, 40.0]
    //
    // The local derivative of relu is 1 where input > 0 and 0 everywhere else,
    // so the chain rule gives:
    //
    //   dL/dx_0 = 10.0 * 0 = 0.0    (input = -2.0, clamped)
    //   dL/dx_1 = 20.0 * 0 = 0.0    (input =  0.0, boundary → 0 by convention)
    //   dL/dx_2 = 30.0 * 1 = 30.0   (input =  0.5, passed through)
    //   dL/dx_3 = 40.0 * 1 = 40.0   (input =  3.0, passed through)
    let input = Tensor::new(vec![-2.0, 0.0, 0.5, 3.0], vec![1, 4]);
    let d_output = Tensor::new(vec![10.0, 20.0, 30.0, 40.0], vec![1, 4]);
    let d_input = Tensor::relu_backward(&input, &d_output);
    assert_eq!(d_input.shape(), &[1, 4]);
    assert_eq!(d_input.data(), &[0.0, 0.0, 30.0, 40.0]);
  }
}
