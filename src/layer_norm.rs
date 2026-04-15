use crate::tensor::Tensor;

pub struct LayerNorm {
  pub gamma: Tensor,
  pub beta: Tensor,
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

  /// Apply layer normalization to a 2D tensor of shape [seq_len, dim].
  /// Each row is normalized independently. Returns a new tensor of the same shape.
  pub fn forward(&self, input: &Tensor) -> Tensor {
    let mut data = vec![0.0; input.data().len()];
    let num_cols = input.shape()[1];
    for (row_idx, row) in input.rows().enumerate() {
      let row_start = row_idx * num_cols;
      let mean = row.iter().copied().sum::<f32>() / num_cols as f32;
      let variance = row
        .iter()
        .copied()
        .map(|v| (v - mean) * (v - mean))
        .sum::<f32>()
        / num_cols as f32;

      for col_idx in 0..num_cols {
        let norm = (row[col_idx] - mean) / (variance + LayerNorm::EPS).sqrt();
        data[row_start + col_idx] = norm * self.gamma.get(&[col_idx]) + self.beta.get(&[col_idx]);
      }
    }
    Tensor::new(data, input.shape().to_vec())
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
  /// - `input`:    the `x` that was fed into `forward`, shape `[M, N]`.
  /// - `d_output`: the upstream gradient `dL/dy`, shape `[M, N]`.
  pub fn backward(&self, input: &Tensor, d_output: &Tensor) -> (Tensor, Tensor, Tensor) {
    let num_cols = d_output.dim(1);
    let num_rows = d_output.dim(0);
    let mut d_input = Tensor::zeros(input.shape().to_vec());
    let mut d_gamma = Tensor::zeros(self.gamma.shape().to_vec());
    let mut d_beta = Tensor::zeros(self.beta.shape().to_vec());
    // ─────────────────────────────────────────────────────────────────────────
    // Step 1: recompute x̂ from `input`. This is the same math as `forward`
    // (see lines 27–39 above) minus the γ/β step. You need x̂ for BOTH
    // d_gamma and d_input, so compute it once here and reuse.
    //
    // For each row x = [x_0, x_1, ..., x_{N-1}] in `input`:
    //
    //   N        = num_cols  (length of the row)
    //   μ        = (x_0 + x_1 + ... + x_{N-1}) / N           ← row mean
    //   σ²       = ((x_0 - μ)² + (x_1 - μ)² + ...) / N       ← row variance
    //   stddev   = sqrt(σ² + ε)                              ← ε = LayerNorm::EPS
    //   x̂_i      = (x_i - μ) / stddev      for each i        ← the normalized row
    //
    // Store x̂ in a tensor the same shape as `input`, one row at a time.
    // ─────────────────────────────────────────────────────────────────────────
    // PERF: x_hat (and more?) could be cached from the forward pass, before *y/B
    let mut stddevs = Vec::with_capacity(input.dim(0));
    let mut x_hat = Tensor::zeros(input.shape().to_vec());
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
        x_hat.data[row_start + col_idx] = norm;
      }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Step 2: d_beta — already done. Column-wise sum of d_output.
    // ─────────────────────────────────────────────────────────────────────────
    for row_idx in 0..num_rows {
      // PERF: fuse with step 3
      for col_idx in 0..num_cols {
        d_beta.data[col_idx] += d_output.get(&[row_idx, col_idx]);
      }
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Step 3: d_gamma — column-wise sum of d_output · x̂ (elementwise).
    //
    //   d_gamma[i] = Σ_rows  d_output[row, i] · x̂[row, i]
    // ─────────────────────────────────────────────────────────────────────────
    for row_idx in 0..num_rows {
      for col_idx in 0..num_cols {
        d_gamma.data[col_idx] += d_output.get(&[row_idx, col_idx]) * x_hat.get(&[row_idx, col_idx]);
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
        mean_d_x_hat_x_hat += d_x_hat_i * x_hat.get(&[row_idx, col_idx]);
      }
      mean_d_x_hat /= num_cols as f32;
      mean_d_x_hat_x_hat /= num_cols as f32;
      let inv_stddev = 1.0 / stddevs[row_idx];
      for col_idx in 0..num_cols {
        let d_x_hat_i = d_x_hat_is[col_idx];
        let x_hat_i = x_hat.get(&[row_idx, col_idx]);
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

    let (analytical_d_input, _d_gamma, _d_beta) = ln.backward(&input, &d_output);

    let numerical_d_input = numerical_gradient(&input, |x| {
      let y = ln.forward(x);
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

    let (_d_input, analytical_d_gamma, _d_beta) = ln.backward(&input, &d_output);

    // Numerical gradient: treat γ as the variable being perturbed. The scalar
    // loss is the inner product of d_output with the forward output.
    let numerical_d_gamma = numerical_gradient(&ln.gamma, |gamma| {
      let probe = LayerNorm {
        gamma: gamma.clone(),
        beta: ln.beta.clone(),
      };
      let y = probe.forward(&input);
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
    let (_d_input, _d_gamma, d_beta) = ln.backward(&input, &d_output);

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
    let output = ln.forward(&input);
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
    let output = ln.forward(&input);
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
    let output = ln.forward(&input);
    let data = output.data();
    // same normalization as before: [-1.3416, -0.4472, 0.4472, 1.3416]
    // then: gamma * norm + beta = 2 * norm + 1
    assert!((data[0] - (-1.3416 * 2.0 + 1.0)).abs() < 1e-3);
    assert!((data[1] - (-0.4472 * 2.0 + 1.0)).abs() < 1e-3);
    assert!((data[2] - (0.4472 * 2.0 + 1.0)).abs() < 1e-3);
    assert!((data[3] - (1.3416 * 2.0 + 1.0)).abs() < 1e-3);
  }
}
