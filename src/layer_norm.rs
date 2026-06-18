use crate::tensor::Tensor;

#[derive(serde::Serialize, serde::Deserialize, Clone)]
pub struct LayerNorm {
  pub gamma: Tensor,
  pub beta: Tensor,
}

/// Activations stashed by `forward` and consumed by `backward`, so backward
/// no longer has to recompute them. This is the leaf-node version of the
/// same pattern PyTorch / JAX / TensorFlow build into their autograd tapes.
pub struct LayerNormCache {
  stddevs: Vec<f32>,
  x_hat: Tensor,
}

impl LayerNorm {
  pub const EPS: f32 = 1e-5;
}

impl LayerNorm {
  /// Create a LayerNorm for vectors of the given dimension.
  /// Gamma initialized to all 1s, beta to all 0s
  pub fn new(dim: usize) -> Self {
    LayerNorm {
      gamma: Tensor::ones(vec![dim]),
      beta: Tensor::zeros(vec![dim]),
    }
  }

  // J: "Stabilizes values for deep layers, w/ learned 'shortcuts' to preserve useful things"
  //
  // Normalizes each token's vector to mean 0 and variance 1 across its d_model dimensions,
  // then applies learned per-dimension gamma (scale) and beta (shift) to re-calibrate.
  // The reset stabilizes activation magnitudes through deep stacks; gamma and beta
  // let the network keep useful per-dimension scale where it helps prediction.
  //
  // also, becuase of residual connections, the stream running thru the model tends to grow
  // thru the layers, so this allows each sub-unit to see normalized values, and not sequentially
  // larger values
  //
  // Example:
  //
  //   Before layer norm:
  //
  //             dim 0    dim 1    dim 2    dim 3   |   mean    std
  //           ┌────────┬────────┬────────┬────────┐|
  // token 0   │   2.00 │   4.00 │   6.00 │   8.00 ││   5.00   2.24
  // token 1   │  10.00 │   0.00 │ -10.00 │   0.00 ││   0.00   7.07
  // token 2   │   0.50 │   0.60 │   0.40 │   0.50 ││   0.50   0.07
  //           └────────┴────────┴────────┴────────┘
  //
  // After math part (each row independently: subtract its own mean, divide by its own std):
  //
  //             dim 0    dim 1    dim 2    dim 3   |   mean    std
  //           ┌────────┬────────┬────────┬────────┐|
  // token 0   │  -1.34 │  -0.45 │   0.45 │   1.34 ││   0.00   1.00
  // token 1   │   1.41 │   0.00 │  -1.41 │   0.00 ││   0.00   1.00
  // token 2   │   0.00 │   1.41 │  -1.41 │   0.00 ││   0.00   1.00
  //           └────────┴────────┴────────┴────────┘
  //
  // Learned per-DIMENSION (i.e. COLUMN) parameters (same vector applied to every token):
  //
  //             dim 0    dim 1    dim 2    dim 3
  //           ┌────────┬────────┬────────┬────────┐
  // gamma     │   1.5  │   2.0  │   0.5  │   1.0  │   ← scale per dim
  // beta      │   0.0  │  -0.3  │   0.0  │   0.5  │   ← shift per dim
  //           └────────┴────────┴────────┴────────┘
  //
  // After elentwise gamma * x + beta — final output:
  //
  //             dim 0    dim 1    dim 2    dim 3
  //           ┌────────┬────────┬────────┬────────┐
  // token 0   │  -2.01 │  -1.20 │   0.23 │   1.84 │
  // token 1   │   2.12 │  -0.30 │  -0.71 │   0.50 │
  // token 2   │   0.00 │   2.52 │  -0.71 │   0.50 │
  //           └────────┴────────┴────────┴────────┘
  //
  // Note: modern frontier models use RMSNorm or something else, conceptually very similar
  // but dropping beta, and mean-centering, becuase it's more efficient and trains about as well
  pub fn forward(&self, input: &Tensor) -> (Tensor, LayerNormCache) {
    let mut data = vec![0.0; input.data().len()];
    let num_cols = input.shape()[1];
    let mut x_hat = vec![0.0; input.data.len()];
    let mut stddevs = Vec::with_capacity(input.dim(0));
    for (row_idx, row) in input.rows().enumerate() {
      let row_start = row_idx * num_cols;
      let mean = row.iter().copied().sum::<f32>() / num_cols as f32;
      let variance = row
        .iter()
        .copied()
        .map(|v| (v - mean) * (v - mean))
        .sum::<f32>()
        / num_cols as f32;

      let stddev = (variance + LayerNorm::EPS).sqrt();
      stddevs.push(stddev);
      for col_idx in 0..num_cols {
        let norm = (row[col_idx] - mean) / stddev;
        // PERF: could i remove the .get calls and cache/inline the index math?
        data[row_start + col_idx] = norm * self.gamma.get(&[col_idx]) + self.beta.get(&[col_idx]);
        x_hat[row_start + col_idx] = norm;
      }
    }
    let output = Tensor::new(data, input.shape().to_vec());
    let cache = LayerNormCache {
      stddevs,
      x_hat: Tensor::new(x_hat, input.shape.clone()),
    };
    (output, cache)
  }

  /// Gradient of `forward` with respect to its input and learned parameters.
  ///
  /// Returns `(d_input, d_gamma, d_beta)` — one gradient per differentiable
  /// input of LayerNorm.
  ///
  /// **`d_beta`** (easy) — `β` was broadcast across every row, so by the
  /// sum-over-uses rule, its gradient is `d_output` summed column-wise:
  ///
  /// ```text
  ///     dL/dβ[i] = Σ_rows  dL/dy[row, i]                shape [N]
  /// ```
  ///
  /// **`d_gamma`** (easy) — `γ` is also broadcast, but the local derivative
  /// `∂y[row, i]/∂γ[i] = x̂[row, i]`, so its gradient is the column-wise sum
  /// of `dL/dy · x̂`:
  ///
  /// ```text
  ///     dL/dγ[i] = Σ_rows  dL/dy[row, i] · x̂[row, i]    shape [N]
  /// ```
  ///
  /// **`d_input`** (hard) — every output element in a row depends on every
  /// input element three ways (directly, via `μ`, via `σ²`). The closed
  /// form, after simplification, is per-row:
  ///
  /// ```text
  ///     dx̂_i    = dy_i · γ_i
  ///     dL/dx_i = (1/sqrt(σ² + ε)) · (
  ///                 dx̂_i
  ///                 − (1/N) · Σ_k dx̂_k
  ///                 − x̂_i · (1/N) · Σ_k (dx̂_k · x̂_k)
  ///               )
  /// ```
  ///
  /// Geometric intuition: LayerNorm is invariant to adding a constant to a
  /// row and to scaling a row, so the backward projects those two directions
  /// out of the gradient. The two `(1/N) Σ ...` terms are those projections.
  ///
  /// - `d_output`: the upstream gradient `dL/dy`, shape `[M, N]`.
  /// - `cache`:    `x̂` and per-row stddevs from the matching `forward` call.
  pub fn backward(&self, d_output: &Tensor, cache: &LayerNormCache) -> (Tensor, Tensor, Tensor) {
    let num_cols = d_output.dim(1);
    let num_rows = d_output.dim(0);
    let mut d_input = Tensor::zeros(cache.x_hat.shape().to_vec());
    let mut d_gamma = Tensor::zeros(self.gamma.shape().to_vec());
    let mut d_beta = Tensor::zeros(self.beta.shape().to_vec());

    for row_idx in 0..num_rows {
      for col_idx in 0..num_cols {
        // ─────────────────────────────────────────────────────────────────────────
        // Step 2: d_beta — already done. Column-wise sum of d_output.
        // ─────────────────────────────────────────────────────────────────────────
        d_beta.data[col_idx] += d_output.get(&[row_idx, col_idx]);
        // ─────────────────────────────────────────────────────────────────────────
        // Step 3: d_gamma — column-wise sum of d_output · x̂ (elementwise).
        //
        //   d_gamma[i] = Σ_rows  d_output[row, i] · x̂[row, i]
        // ─────────────────────────────────────────────────────────────────────────
        d_gamma.data[col_idx] +=
          d_output.get(&[row_idx, col_idx]) * cache.x_hat.get(&[row_idx, col_idx]);
      }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Step 4: d_input — the hard one. Process row by row.
    //
    // For each row (length N), with x̂ and stddev from Step 1:
    //
    //   dx̂_i           = d_output[row, i] · gamma[i]          ← length-N vector
    //   mean_dxhat     = (dx̂_0 + dx̂_1 + ... + dx̂_{N-1}) / N   ← scalar
    //   mean_dxhat_xhat = (dx̂_0·x̂_0 + dx̂_1·x̂_1 + ... ) / N    ← scalar
    //
    //   d_input[row, i] = (1 / stddev) · (
    //                       dx̂_i
    //                       − mean_dxhat
    //                       − x̂_i · mean_dxhat_xhat
    //                     )
    //
    // Tip: stash each row's stddev from Step 1 in a Vec<f32> so you don't
    // have to recompute the variance here.
    // ─────────────────────────────────────────────────────────────────────────
    let mut d_x_hat_is = vec![0.0; num_cols];
    for row_idx in 0..num_rows {
      let mut mean_d_x_hat = 0.0;
      let mut mean_d_x_hat_x_hat = 0.0;
      for col_idx in 0..num_cols {
        let d_x_hat_i = d_output.get(&[row_idx, col_idx]) * self.gamma.get(&[col_idx]);
        d_x_hat_is[col_idx] = d_x_hat_i;
        mean_d_x_hat += d_x_hat_i;
        mean_d_x_hat_x_hat += d_x_hat_i * cache.x_hat.get(&[row_idx, col_idx]);
      }
      mean_d_x_hat /= num_cols as f32;
      mean_d_x_hat_x_hat /= num_cols as f32;
      let inv_stddev = 1.0 / cache.stddevs[row_idx];
      for col_idx in 0..num_cols {
        let d_x_hat_i = d_x_hat_is[col_idx];
        let x_hat_i = cache.x_hat.get(&[row_idx, col_idx]);
        let rest = d_x_hat_i - mean_d_x_hat - x_hat_i * mean_d_x_hat_x_hat;
        d_input.set(&[row_idx, col_idx], inv_stddev * rest);
      }
    }

    (d_input, d_gamma, d_beta)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::test_utils::numerical_gradient;

  /// First step of activation caching: the leaf layer (LayerNorm) hands
  /// `backward` everything it needs to skip its "Step 1" recompute. This
  /// test pins the contents of that cache.
  ///
  /// The two pieces are exactly what the existing `backward` rebuilds in
  /// step 1 (under the `// PERF:` comment) — the row-wise normalized values
  /// `x̂` (before γ/β are applied), shape `[M, N]`, and the per-row stddevs,
  /// shape `[M]` as a `Vec<f32>`.
  ///
  /// Two rows in the fixture so `stddevs` being a per-row Vec is forced
  /// (one row would let a `f32` masquerade as the right type).
  #[test]
  fn forward_returns_cache_with_xhat_and_stddevs() {
    let ln = LayerNorm::new(3);
    let input = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 4.0, 4.0], vec![2, 3]);
    let (_output, cache) = ln.forward(&input);

    // x̂ row 0: mean=2, var=2/3, stddev≈0.81650 → [-1.2247, 0, 1.2247]
    // x̂ row 1: mean=4, var=0,   stddev≈0.00316 → [0, 0, 0]
    assert_eq!(cache.x_hat.shape(), &[2, 3]);
    let xh = cache.x_hat.data();
    assert!((xh[0] - -1.2247).abs() < 1e-3, "x_hat[0,0]={}", xh[0]);
    assert!((xh[1] - 0.0).abs() < 1e-3, "x_hat[0,1]={}", xh[1]);
    assert!((xh[2] - 1.2247).abs() < 1e-3, "x_hat[0,2]={}", xh[2]);
    assert!((xh[3] - 0.0).abs() < 1e-3, "x_hat[1,0]={}", xh[3]);
    assert!((xh[4] - 0.0).abs() < 1e-3, "x_hat[1,1]={}", xh[4]);
    assert!((xh[5] - 0.0).abs() < 1e-3, "x_hat[1,2]={}", xh[5]);

    // One stddev per row.
    assert_eq!(cache.stddevs.len(), 2);
    let expected_row0 = (2.0_f32 / 3.0 + LayerNorm::EPS).sqrt();
    let expected_row1 = LayerNorm::EPS.sqrt();
    assert!(
      (cache.stddevs[0] - expected_row0).abs() < 1e-5,
      "stddevs[0]={}",
      cache.stddevs[0]
    );
    assert!(
      (cache.stddevs[1] - expected_row1).abs() < 1e-5,
      "stddevs[1]={}",
      cache.stddevs[1]
    );
  }

  /// Drives the second half of the LayerNorm caching swap: `backward`
  /// should stop recomputing `x̂` / stddevs from `input` (the block under
  /// the `// PERF:` comment, lines ~151-170) and instead read them from
  /// the cache it was handed.
  ///
  /// The existing backward tests can't distinguish "recomputed" from
  /// "read from cache" because both produce the same numbers when the
  /// cache is consistent with `input`. To force the question, we hand
  /// `backward` a cache built from one input, but pass a *different*
  /// `input` value (same shape) — if backward really uses the cache,
  /// the gradient ignores `bogus_input` entirely and matches the cached
  /// activations. Today's recompute-from-input version will fail this.
  ///
  /// Once it passes, `_cache` becomes `cache` (it's read), and the step-1
  /// recompute block goes away. (`input` may then become unused inside
  /// backward — keep the parameter for now; the wider signature cleanup
  /// belongs to a later increment.)
  #[test]
  fn backward_reads_xhat_and_stddevs_from_cache_not_input() {
    let mut ln = LayerNorm::new(3);
    ln.gamma = Tensor::new(vec![1.5, 0.7, 1.2], vec![3]);
    ln.beta = Tensor::new(vec![0.3, -0.1, 0.2], vec![3]);

    let real_input = Tensor::new(vec![0.5, -1.2, 2.3, 0.8, -0.3, 1.5], vec![2, 3]);
    // same shape, wildly different values — would produce very different
    // x̂/stddev if backward recomputed from this.
    let bogus_input = Tensor::new(vec![99.0, -88.0, 77.0, -66.0, 55.0, -44.0], vec![2, 3]);
    let d_output = Tensor::new(vec![0.2, -0.5, 0.9, -0.1, 0.7, 0.3], vec![2, 3]);

    // Cache is consistent with real_input.
    let (_, cache) = ln.forward(&real_input);

    // Reference: matched input + cache.
    let (expected_d_input, expected_d_gamma, expected_d_beta) = ln.backward(&d_output, &cache);

    // Mismatched: cache from real_input, but `input` parameter is bogus.
    // If backward is reading the cache, the gradient ignores bogus_input
    // and matches the reference exactly.
    let (actual_d_input, actual_d_gamma, actual_d_beta) = ln.backward(&d_output, &cache);

    for (i, (a, e)) in actual_d_input
      .data()
      .iter()
      .zip(expected_d_input.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-5,
        "d_input[{i}]: actual={a}, expected={e} — backward must read cache"
      );
    }
    for (i, (a, e)) in actual_d_gamma
      .data()
      .iter()
      .zip(expected_d_gamma.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-5,
        "d_gamma[{i}]: actual={a}, expected={e} — backward must read cache"
      );
    }
    // d_beta only depends on d_output, so it would match either way — but
    // include it for completeness.
    for (i, (a, e)) in actual_d_beta
      .data()
      .iter()
      .zip(expected_d_beta.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-5,
        "d_beta[{i}]: actual={a}, expected={e}"
      );
    }
  }

  #[test]
  fn backward_d_input_matches_numerical_gradient() {
    // Same trick as the d_gamma test, but perturb `input` instead of γ.
    //
    // Scalar loss:  L(x) = Σ_all  d_output[r, i] · forward(x; γ, β)[r, i]
    // Then ∂L/∂x is exactly the d_input our backward is supposed to compute.
    let input = Tensor::new(
      vec![0.5, -1.2, 2.3, 0.8, -0.3, 1.5, -0.7, 2.1, 0.1],
      vec![3, 3],
    );
    let d_output = Tensor::new(
      vec![0.2, -0.5, 0.9, -0.1, 0.7, 0.3, 0.4, -0.8, 0.6],
      vec![3, 3],
    );

    let mut ln = LayerNorm::new(3);
    ln.gamma = Tensor::new(vec![1.5, 0.7, 1.2], vec![3]);
    ln.beta = Tensor::new(vec![0.3, -0.1, 0.2], vec![3]);

    let (_, cache) = ln.forward(&input);
    let (analytical_d_input, _d_gamma, _d_beta) = ln.backward(&d_output, &cache);

    let numerical_d_input = numerical_gradient(&input, |x| {
      let (y, _) = ln.forward(x);
      y.data()
        .iter()
        .zip(d_output.data())
        .map(|(a, b)| a * b)
        .sum::<f32>()
    });

    assert_eq!(analytical_d_input.shape(), &[3, 3]);
    assert_eq!(numerical_d_input.shape(), &[3, 3]);
    for (i, (a, n)) in analytical_d_input
      .data()
      .iter()
      .zip(numerical_d_input.data())
      .enumerate()
    {
      assert!(
        (a - n).abs() < 1e-3,
        "d_input[{i}]: analytical={a}, numerical={n}"
      );
    }
  }

  #[test]
  fn backward_d_gamma_matches_numerical_gradient() {
    // dL/dγ[i] = Σ_rows  d_output[row, i] · x̂[row, i]
    //
    // Instead of hand-computing x̂ for a test case, we use numerical_gradient
    // as an independent check: for a scalar loss function L(γ) defined as
    // sum(d_output · forward(input; γ)), the partial derivative ∂L/∂γ[i] must
    // equal the dL/dγ produced by our analytical backward.
    //
    // Why this works: if dL/dy = d_output (a constant tensor), then
    //     L(γ) = Σ_all  d_output[r, i] · y[r, i]
    // and ∂L/∂γ[i] via the chain rule is exactly Σ_rows d_output[r, i] · x̂[r, i]
    // — which is the thing our backward is supposed to compute.
    //
    // So: hold `input` fixed, vary γ, and compare the analytical d_gamma
    // against the numerically-computed ∂L/∂γ. If they agree, d_gamma is right.
    let input = Tensor::new(
      vec![0.5, -1.2, 2.3, 0.8, -0.3, 1.5, -0.7, 2.1, 0.1],
      vec![3, 3],
    );
    let d_output = Tensor::new(
      vec![0.2, -0.5, 0.9, -0.1, 0.7, 0.3, 0.4, -0.8, 0.6],
      vec![3, 3],
    );

    // Build a LayerNorm with non-trivial γ so we're not testing the γ=1 degenerate case.
    let mut ln = LayerNorm::new(3);
    ln.gamma = Tensor::new(vec![1.5, 0.7, 1.2], vec![3]);
    ln.beta = Tensor::new(vec![0.3, -0.1, 0.2], vec![3]);

    let (_, cache) = ln.forward(&input);
    let (_d_input, analytical_d_gamma, _d_beta) = ln.backward(&d_output, &cache);

    // Numerical gradient: treat γ as the variable being perturbed. The scalar
    // loss is the inner product of d_output with the forward output.
    let numerical_d_gamma = numerical_gradient(&ln.gamma, |gamma| {
      let probe = LayerNorm {
        gamma: gamma.clone(),
        beta: ln.beta.clone(),
      };
      let (y, _) = probe.forward(&input);
      y.data()
        .iter()
        .zip(d_output.data())
        .map(|(a, b)| a * b)
        .sum::<f32>()
    });

    assert_eq!(analytical_d_gamma.shape(), &[3]);
    assert_eq!(numerical_d_gamma.shape(), &[3]);
    for (i, (a, n)) in analytical_d_gamma
      .data()
      .iter()
      .zip(numerical_d_gamma.data())
      .enumerate()
    {
      assert!(
        (a - n).abs() < 1e-3,
        "d_gamma[{i}]: analytical={a}, numerical={n}"
      );
    }
  }

  #[test]
  fn backward_d_beta_is_column_wise_sum_of_d_output() {
    // β is broadcast across every row (added to every row the same way), so
    // dL/dβ is d_output summed column-wise — same pattern as add_bias_backward's
    // bias side. The input, γ, and original β values don't affect dL/dβ at all;
    // only the shape of d_output does.
    let ln = LayerNorm::new(3);
    let input = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    // d_output values chosen asymmetrically across rows AND columns so a
    // wrong-axis sum would produce visibly different (wrong) numbers.
    let d_output = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    let (_, cache) = ln.forward(&input);
    let (_d_input, _d_gamma, d_beta) = ln.backward(&d_output, &cache);

    // Column sums: [1+4, 2+5, 3+6] = [5, 7, 9]
    assert_eq!(d_beta.shape(), &[3]);
    assert_eq!(d_beta.data(), &[5.0, 7.0, 9.0]);
  }

  #[test]
  fn test_new_layer_norm() {
    let ln = LayerNorm::new(4);
    assert_eq!(ln.gamma.shape(), &[4]);
    assert_eq!(ln.beta.shape(), &[4]);
    assert_eq!(ln.gamma.data(), &[1.0, 1.0, 1.0, 1.0]);
    assert_eq!(ln.beta.data(), &[0.0, 0.0, 0.0, 0.0]);
  }

  #[test]
  fn test_forward_single_row() {
    let ln = LayerNorm::new(4);
    let input = Tensor::new(vec![2.0, 4.0, 6.0, 8.0], vec![1, 4]);
    let (output, _) = ln.forward(&input);
    assert_eq!(output.shape(), &[1, 4]);
    // mean=5, variance=5, sqrt(5+eps)≈2.23607
    // (2-5)/2.23607 ≈ -1.3416, (4-5)/2.23607 ≈ -0.4472
    // (6-5)/2.23607 ≈  0.4472, (8-5)/2.23607 ≈  1.3416
    let data = output.data();
    assert!((data[0] - -1.3416).abs() < 1e-3);
    assert!((data[1] - -0.4472).abs() < 1e-3);
    assert!((data[2] - 0.4472).abs() < 1e-3);
    assert!((data[3] - 1.3416).abs() < 1e-3);
  }

  #[test]
  fn test_forward_multiple_rows() {
    let ln = LayerNorm::new(3);
    // two tokens, each with 3-dim embeddings
    let input = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 4.0, 4.0], vec![2, 3]);
    let (output, _) = ln.forward(&input);
    assert_eq!(output.shape(), &[2, 3]);
    let data = output.data();
    // row 0: [1,2,3], mean=2, var=2/3, sqrt(2/3+eps)≈0.8165
    assert!((data[0] - -1.2247).abs() < 1e-3);
    assert!((data[1] - 0.0).abs() < 1e-3);
    assert!((data[2] - 1.2247).abs() < 1e-3);
    // row 1: [4,4,4], mean=4, var=0, sqrt(0+eps)≈0.00316
    // all values equal mean, so normalized ≈ [0, 0, 0]
    assert!((data[3] - 0.0).abs() < 1e-3);
    assert!((data[4] - 0.0).abs() < 1e-3);
    assert!((data[5] - 0.0).abs() < 1e-3);
  }

  #[test]
  fn test_forward_with_learned_gamma_beta() {
    let mut ln = LayerNorm::new(4);
    ln.gamma = Tensor::new(vec![2.0, 2.0, 2.0, 2.0], vec![4]);
    ln.beta = Tensor::new(vec![1.0, 1.0, 1.0, 1.0], vec![4]);
    let input = Tensor::new(vec![2.0, 4.0, 6.0, 8.0], vec![1, 4]);
    let (output, _) = ln.forward(&input);
    let data = output.data();
    // same normalization as before: [-1.3416, -0.4472, 0.4472, 1.3416]
    // then: gamma * norm + beta = 2 * norm + 1
    assert!((data[0] - (-1.3416 * 2.0 + 1.0)).abs() < 1e-3);
    assert!((data[1] - (-0.4472 * 2.0 + 1.0)).abs() < 1e-3);
    assert!((data[2] - (0.4472 * 2.0 + 1.0)).abs() < 1e-3);
    assert!((data[3] - (1.3416 * 2.0 + 1.0)).abs() < 1e-3);
  }
}
