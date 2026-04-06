use crate::tensor::Tensor;

pub struct MultiHeadAttention {
  /// all *query* weights, 1 col per head
  pub w_q: Tensor,
  /// all *key* weights, 1 col per head
  pub w_k: Tensor,
  /// all *value* weights, 1 col per head
  pub w_v: Tensor,
  /// output matrix to combine results from n_heads back into one
  pub w_o: Tensor,
  pub num_heads: usize,
}

impl MultiHeadAttention {
  /// Create a new multi-head attention module.
  /// `d_model` is the full embedding dimension.
  /// `num_heads` is how many attention heads to split into.
  /// d_model must be divisible by num_heads.
  pub fn new(d_model: usize, num_heads: usize) -> Self {
    assert!(d_model % num_heads == 0);
    MultiHeadAttention {
      w_q: Tensor::zeros(vec![d_model, d_model]),
      w_k: Tensor::zeros(vec![d_model, d_model]),
      w_v: Tensor::zeros(vec![d_model, d_model]),
      w_o: Tensor::zeros(vec![d_model, d_model]),
      num_heads,
    }
  }
  /// Run multi-head attention on input of shape [seq_len, d_model].
  /// Returns [seq_len, d_model].
  pub fn forward(&self, input: &Tensor) -> Tensor {
    // 1. Project input into Q, K, V (matmul with weight matrices)
    let q = input.matmul(&self.w_q);
    let k = input.matmul(&self.w_k);
    let v = input.matmul(&self.w_v);
    let mut outputs = Vec::with_capacity(self.num_heads);
    // 2. Split each into per-head chunks (slice_cols)
    let d_k = self.w_q.dim(0) / self.num_heads;
    for head_idx in 0..self.num_heads {
      let start = head_idx * d_k;
      let end = start + d_k;
      let h_q = q.slice_cols(start, end);
      let h_k = k.slice_cols(start, end);
      let h_v = v.slice_cols(start, end);
      // 3. Run single-head attention on each head
      let h_out = attention(&h_q, &h_k, &h_v);
      outputs.push(h_out);
    }
    // 4. Concatenate the head outputs
    let out = Tensor::concat_cols(&outputs);
    // 5. Multiply by W_O
    out.matmul(&self.w_o)
  }
}

/// Single-head attention: softmax(Q × K^T / √d_k) × V
/// Q: [seq_len, d_k], K: [seq_len, d_k], V: [seq_len, d_v]
/// Returns [seq_len, d_v]
pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Tensor {
  softmax(&causal_mask(&attention_scores(q, k))).matmul(v)
}

/// Apply causal mask: set scores above the diagonal to -infinity,
/// so each token can only attend to itself and earlier tokens.
/// Input: [seq_len, seq_len]. Returns same shape.
pub fn causal_mask(scores: &Tensor) -> Tensor {
  let mut masked = scores.clone();
  for row_idx in 0..scores.shape()[0] {
    for col_idx in 0..scores.shape()[1] {
      if col_idx > row_idx {
        masked.set(&[row_idx, col_idx], f32::NEG_INFINITY);
      }
    }
  }
  masked
}

/// Compute scaled attention scores: (Q × K^T) / √d_k
/// Q and K are both [seq_len, d_k]. Returns [seq_len, seq_len].
pub fn attention_scores(q: &Tensor, k: &Tensor) -> Tensor {
  q.matmul(&k.transpose())
    .scale(1.0 / (q.shape()[1] as f32).sqrt())
}

/// Apply softmax to each row of a 2D tensor.
/// Each row becomes a probability distribution (all positive, sums to 1).
pub fn softmax(input: &Tensor) -> Tensor {
  assert!(input.shape().len() == 2);
  let mut data = Vec::with_capacity(input.data().len());
  for row in input.rows() {
    // subtract the max to avoid overflowing f32
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let row_exp: Vec<_> = row.iter().copied().map(|v| (v - max).exp()).collect();
    let sum = row_exp.iter().sum::<f32>();
    data.extend(row_exp.iter().copied().map(|v| v / sum));
  }
  Tensor::new(data, input.shape().to_vec())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_softmax_single_row() {
    // softmax([1, 2, 3]) = [e^1, e^2, e^3] / sum
    // e^1 ≈ 2.7183, e^2 ≈ 7.3891, e^3 ≈ 20.0855
    // sum ≈ 30.1929
    // result ≈ [0.0900, 0.2447, 0.6652]
    let input = Tensor::new(vec![1.0, 2.0, 3.0], vec![1, 3]);
    let output = softmax(&input);
    assert_eq!(output.shape(), &[1, 3]);
    let data = output.data();
    assert!((data[0] - 0.0900).abs() < 1e-3);
    assert!((data[1] - 0.2447).abs() < 1e-3);
    assert!((data[2] - 0.6652).abs() < 1e-3);
    // should sum to 1
    let sum: f32 = data.iter().sum();
    assert!((sum - 1.0).abs() < 1e-5);
  }

  #[test]
  fn test_softmax_multiple_rows() {
    // Two rows, each should be softmax'd independently
    let input = Tensor::new(
      vec![
        1.0, 2.0, 3.0, // row 0
        0.0, 0.0, 0.0, // row 1: all equal → uniform distribution
      ],
      vec![2, 3],
    );
    let output = softmax(&input);
    assert_eq!(output.shape(), &[2, 3]);
    let data = output.data();
    // row 0: same as single-row test
    assert!((data[0] - 0.0900).abs() < 1e-3);
    assert!((data[1] - 0.2447).abs() < 1e-3);
    assert!((data[2] - 0.6652).abs() < 1e-3);
    // row 1: e^0 = 1 for all, so 1/3 each
    assert!((data[3] - 0.3333).abs() < 1e-3);
    assert!((data[4] - 0.3333).abs() < 1e-3);
    assert!((data[5] - 0.3333).abs() < 1e-3);
  }

  #[test]
  fn test_softmax_numerical_stability() {
    // Large values would overflow f32 with naive e^x.
    // softmax result should still be valid probabilities.
    let input = Tensor::new(vec![1000.0, 1001.0, 1002.0], vec![1, 3]);
    let output = softmax(&input);
    let data = output.data();
    // Same relative differences as [0, 1, 2], so same result as [1, 2, 3]
    assert!((data[0] - 0.0900).abs() < 1e-3);
    assert!((data[1] - 0.2447).abs() < 1e-3);
    assert!((data[2] - 0.6652).abs() < 1e-3);
    let sum: f32 = data.iter().sum();
    assert!((sum - 1.0).abs() < 1e-5);
  }

  #[test]
  fn test_scaled_attention_scores() {
    // 2 tokens, dimension 4
    // Q and K are [2, 4] tensors
    let q = Tensor::new(vec![1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0], vec![2, 4]);
    let k = Tensor::new(vec![1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0], vec![2, 4]);
    // Q × K^T gives [2, 2] scores, then scale by 1/√4 = 1/2
    // Q[0]·K[0] = 1+0+1+0 = 2, scaled = 1.0
    // Q[0]·K[1] = 0+0+0+0 = 0, scaled = 0.0
    // Q[1]·K[0] = 0+0+0+0 = 0, scaled = 0.0
    // Q[1]·K[1] = 0+1+0+1 = 2, scaled = 1.0
    let scores = attention_scores(&q, &k);
    assert_eq!(scores.shape(), &[2, 2]);
    let data = scores.data();
    assert!((data[0] - 1.0).abs() < 1e-5);
    assert!((data[1] - 0.0).abs() < 1e-5);
    assert!((data[2] - 0.0).abs() < 1e-5);
    assert!((data[3] - 1.0).abs() < 1e-5);
  }

  #[test]
  fn test_causal_mask() {
    // 3x3 scores matrix — represents 3 tokens
    let scores = Tensor::new(
      vec![
        1.0, 2.0, 3.0, // token 0's scores against tokens 0, 1, 2
        4.0, 5.0, 6.0, // token 1's scores
        7.0, 8.0, 9.0, // token 2's scores
      ],
      vec![3, 3],
    );
    let masked = causal_mask(&scores);
    assert_eq!(masked.shape(), &[3, 3]);
    let data = masked.data();
    // token 0 can only see itself
    assert_eq!(data[0], 1.0);
    assert_eq!(data[1], f32::NEG_INFINITY);
    assert_eq!(data[2], f32::NEG_INFINITY);
    // token 1 can see tokens 0 and 1
    assert_eq!(data[3], 4.0);
    assert_eq!(data[4], 5.0);
    assert_eq!(data[5], f32::NEG_INFINITY);
    // token 2 can see all tokens (0, 1, 2)
    assert_eq!(data[6], 7.0);
    assert_eq!(data[7], 8.0);
    assert_eq!(data[8], 9.0);
  }

  #[test]
  fn test_causal_attention() {
    // 3 tokens, d_k = 2, d_v = 2
    // Token 0 can only see itself, so its output must equal its own value.
    let q = Tensor::new(
      vec![
        1.0, 0.0, // token 0
        1.0, 0.0, // token 1
        1.0, 0.0, // token 2
      ],
      vec![3, 2],
    );
    let k = Tensor::new(
      vec![
        1.0, 0.0, // token 0
        1.0, 0.0, // token 1
        1.0, 0.0, // token 2
      ],
      vec![3, 2],
    );
    let v = Tensor::new(
      vec![
        1.0, 0.0, // token 0 value
        0.0, 1.0, // token 1 value
        0.0, 0.0, // token 2 value
      ],
      vec![3, 2],
    );

    let output = attention(&q, &k, &v);
    let data = output.data();

    // Token 0 can only attend to itself → output = [1.0, 0.0]
    assert!((data[0] - 1.0).abs() < 1e-3);
    assert!((data[1] - 0.0).abs() < 1e-3);

    // Token 1 sees tokens 0 and 1 equally (same Q·K scores) → average of values
    // average of [1,0] and [0,1] = [0.5, 0.5]
    assert!((data[2] - 0.5).abs() < 1e-3);
    assert!((data[3] - 0.5).abs() < 1e-3);

    // Token 2 sees all three equally → average of [1,0], [0,1], [0,0] = [0.333, 0.333]
    assert!((data[4] - 0.333).abs() < 1e-2);
    assert!((data[5] - 0.333).abs() < 1e-2);
  }

  #[test]
  fn test_multi_head_attention_new() {
    // d_model=8, 2 heads → each head has d_k = d_v = 4
    let mha = MultiHeadAttention::new(8, 2);
    // Should have W_Q, W_K, W_V each of shape [d_model, d_model] = [8, 8]
    // and W_O of shape [d_model, d_model] = [8, 8]
    assert_eq!(mha.w_q.shape(), &[8, 8]);
    assert_eq!(mha.w_k.shape(), &[8, 8]);
    assert_eq!(mha.w_v.shape(), &[8, 8]);
    assert_eq!(mha.w_o.shape(), &[8, 8]);
    assert_eq!(mha.num_heads, 2);
  }

  #[test]
  fn test_multi_head_attention_forward() {
    // d_model=4, 2 heads → d_k = 2 per head
    // 2 tokens
    let mut mha = MultiHeadAttention::new(4, 2);

    // Use identity matrices for W_Q, W_K, W_V so projections are pass-through.
    // This way Q = K = V = input, and we can reason about the result.
    #[rustfmt::skip]
    let identity_4x4 = Tensor::new(
      vec![
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
      ],
      vec![4, 4],
    );

    mha.w_q = identity_4x4.clone();
    mha.w_k = identity_4x4.clone();
    mha.w_v = identity_4x4.clone();
    mha.w_o = identity_4x4;

    let input = Tensor::new(
      vec![
        1.0, 0.0, 0.0, 0.0, // token 0
        1.0, 0.0, 0.0, 0.0, // token 1 (same as token 0)
      ],
      vec![2, 4],
    );

    let output = mha.forward(&input);
    assert_eq!(output.shape(), &[2, 4]);

    // With identity weights and identical tokens:
    // All Q·K scores are equal within each head, so attention weights are uniform.
    // Uniform attention over identical values = the same values back.
    // So output ≈ input.
    let data = output.data();
    assert!((data[0] - 1.0).abs() < 1e-3);
    assert!((data[1] - 0.0).abs() < 1e-3);
    assert!((data[2] - 0.0).abs() < 1e-3);
    assert!((data[3] - 0.0).abs() < 1e-3);
  }
}

// jares's notes
// softmax "picks the winner", but not 100%
// it amplifies differences
