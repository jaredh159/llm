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
}
