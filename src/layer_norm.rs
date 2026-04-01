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
    let num_rows = input.shape()[0];
    let num_cols = input.shape()[1];
    let mut data = vec![0.0; num_rows * num_cols];
    for row_idx in 0..num_rows {
      let row_start = row_idx * num_cols;
      let row = &input.data()[row_start..row_start + num_cols];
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
}

#[cfg(test)]
mod tests {
  use super::*;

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
