#![allow(dead_code, unused_variables)]

use crate::tensor::Tensor;

// jared's notes: FF "turns on/of" features by expanding
// running relu, then compressing, using learned weights

pub struct FeedForward {
  // expansion layer
  pub w1: Tensor, // (learned) [d_model, d_ff]
  pub b1: Tensor, // (learned) [d_ff]
  // compression layer
  pub w2: Tensor, // (learned) [d_ff, d_model]
  pub b2: Tensor, // (learned) [d_model]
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
  pub fn forward(&self, input: &Tensor) -> Tensor {
    // expand the input to match the larger learned "features"
    // of self.w1/2 - think of these like a larger set of
    // features the model learns, we want more than just the
    // current dims, so we expand, run relu, then compress
    let expanded = input.matmul(&self.w1).add_bias(&self.b1);
    // activate/deactivate "features"
    let enhanced_exp = expanded.relu();
    // compress back to model dimensions
    let compressed = enhanced_exp.matmul(&self.w2).add_bias(&self.b2);
    compressed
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

  // #[test]
  fn ffn_forward_with_zeros_produces_zeros() {
    // All weights and biases are zero, so output should be all zeros
    // regardless of input. input: [2, 4], d_model=4, d_ff=8
    let ffn = FeedForward::new(4, 8);
    let input = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0], vec![2, 4]);
    let output = ffn.forward(&input);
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
    let output = ffn.forward(&input);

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
