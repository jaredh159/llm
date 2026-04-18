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

  /// Gradient of `MultiHeadAttention::forward` with respect to its inputs
  /// and parameters.
  ///
  /// Returns `(d_input, d_w_q, d_w_k, d_w_v, d_w_o)`.
  pub fn backward(
    &self,
    input: &Tensor,
    d_output: &Tensor,
  ) -> (Tensor, Tensor, Tensor, Tensor, Tensor) {
    // NB: replaying forward, in future, may cache...
    let q = input.matmul(&self.w_q);
    let k = input.matmul(&self.w_k);
    let v = input.matmul(&self.w_v);
    let mut outputs = Vec::with_capacity(self.num_heads);
    let d_k = self.w_q.dim(0) / self.num_heads;
    for head_idx in 0..self.num_heads {
      let start = head_idx * d_k;
      let end = start + d_k;
      let h_q = q.slice_cols(start, end);
      let h_k = k.slice_cols(start, end);
      let h_v = v.slice_cols(start, end);
      let h_out = attention(&h_q, &h_k, &h_v);
      println!("h_out: {h_out}");
      outputs.push(h_out);
    }
    let concat = Tensor::concat_cols(&outputs);

    // 1. Undo `concat @ W_o` with `matmul_backward` → `d_concat, d_w_o`.
    let (d_concat, d_w_o) = Tensor::matmul_backward(&concat, &self.w_o, d_output);

    // 2. Undo `concat_cols` with `concat_cols_backward` → `Vec<d_h_out>`.
    let d_h_outs = Tensor::concat_cols_backward(&d_concat, &vec![d_k; self.num_heads]);

    // 3. Loop per head: `attention_backward(h_q, h_k, h_v, d_h_out)` →
    //    per-head `(d_h_q, d_h_k, d_h_v)`. Sum each into full-width
    //    `d_q, d_k, d_v` via `slice_cols_backward`.
    let mut d_h_qs = Vec::with_capacity(self.num_heads);
    let mut d_h_ks = Vec::with_capacity(self.num_heads);
    let mut d_h_vs = Vec::with_capacity(self.num_heads);
    for head_idx in 0..self.num_heads {
      let start = head_idx * d_k;
      let end = start + d_k;
      let h_q = q.slice_cols(start, end);
      let h_k = k.slice_cols(start, end);
      let h_v = v.slice_cols(start, end);
      let (d_h_q, d_h_k, d_h_v) = attention_backward(&h_q, &h_k, &h_v, &d_h_outs[head_idx]);
      d_h_qs.push(d_h_q);
      d_h_ks.push(d_h_k);
      d_h_vs.push(d_h_v);
    }
    let d_q = Tensor::concat_cols(&d_h_qs);
    let d_k = Tensor::concat_cols(&d_h_ks);
    let d_v = Tensor::concat_cols(&d_h_vs);

    //  4. Undo the three `input @ W_*` matmuls with `matmul_backward` → three
    //     `d_input` contributions plus `d_w_q, d_w_k, d_w_v`. Sum the three
    //     `d_input`s to get the final `d_input`.
    let (d_input_q, d_w_q) = Tensor::matmul_backward(input, &self.w_q, &d_q);
    let (d_input_k, d_w_k) = Tensor::matmul_backward(input, &self.w_k, &d_k);
    let (d_input_v, d_w_v) = Tensor::matmul_backward(input, &self.w_v, &d_v);
    let d_input = d_input_q.add(&d_input_k).add(&d_input_v);

    (d_input, d_w_q, d_w_k, d_w_v, d_w_o)
  }
}

/// Apply causal mask: set scores above the diagonal to -infinity,
/// so each token can only attend to itself and earlier tokens.
/// Input: [seq_len, seq_len]. Returns same shape.
pub fn causal_mask(scores: &Tensor) -> Tensor {
  apply_causal_mask(scores, f32::NEG_INFINITY)
}

/// Single-head attention: softmax(Q × K^T / √d_k) × V
/// Q: [seq_len, d_k], K: [seq_len, d_k], V: [seq_len, d_v]
/// Returns [seq_len, d_v]
pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor) -> Tensor {
  let scores = attention_scores(q, k);
  let masked = causal_mask(&scores);
  let weights = masked.softmax();
  weights.matmul(v)
}

/// Gradient of `attention` with respect to `q`, `k`, and `v`.
///
/// Forward (for one head):
///
/// ```text
///     scores    = attention_scores(q, k)       // (q @ k^T) / √d_k
///     masked    = causal_mask(scores)
///     weights   = masked.softmax()             // per-row softmax
///     out       = weights @ v
/// ```
///
/// - `q`, `k`, `v`: forward inputs.
/// - `d_output`:    upstream gradient `dL/dout`, shape `[seq_len, d_v]`.
///
/// Returns `(d_q, d_k, d_v)`.
pub fn attention_backward(
  q: &Tensor,
  k: &Tensor,
  v: &Tensor,
  d_output: &Tensor,
) -> (Tensor, Tensor, Tensor) {
  // PERF: could cache weights from forward
  let scores = attention_scores(q, k);
  let masked = causal_mask(&scores);
  let weights = masked.softmax();
  // 1. Undo `weights @ v` with `matmul_backward` → `(d_weights, d_v)`.
  let (d_weights, d_v) = Tensor::matmul_backward(&weights, v, d_output);
  // 2. Undo `masked.softmax()` with `softmax_backward` → `d_masked`.
  let d_masked = Tensor::softmax_backward(&weights, &d_weights);
  // 3. Undo `causal_mask(scores)` with `causal_mask_backward` → `d_scores`.
  let d_scores = causal_mask_backward(&d_masked);
  // 4. Undo `attention_scores(q, k)` with `attention_scores_backward` →
  let (d_q, d_k) = attention_scores_backward(q, k, &d_scores);
  (d_q, d_k, d_v)
}

/// Compute scaled attention scores: (Q × K^T) / √d_k
/// Q and K are both [seq_len, d_k]. Returns [seq_len, seq_len].
pub fn attention_scores(q: &Tensor, k: &Tensor) -> Tensor {
  q.matmul(&k.transpose())
    .scale(1.0 / (q.shape()[1] as f32).sqrt())
}

/// Gradient of `attention_scores` with respect to `q` and `k`.
///
/// Forward:
///
/// ```text
///     scores = (q @ k^T) / √d_k      // shape [seq_len, seq_len]
/// ```
///
/// Backward in two stages:
///
///   1. **Undo the scale.** `scale_backward(d_output, 1/√d_k)` gives us the
///      gradient flowing into the output of `q @ k^T`.
///   2. **Undo the matmul-with-transpose.** Forward was `q @ k^T`. You have
///      a couple of options for the math here, but the cleanest is to use
///      the identity `d(q @ k^T)/d(k^T)` to get `d_k_transposed`, then
///      `transpose_backward` that back into `d_k`. `d_q` drops out of the
///      same `matmul_backward` call.
///
/// - `q`:        forward Q, shape `[seq_len, d_k]`.
/// - `k`:        forward K, shape `[seq_len, d_k]`.
/// - `d_output`: upstream gradient `dL/dscores`, shape `[seq_len, seq_len]`.
///
/// Returns `(d_q, d_k)` matching the shapes of `q` and `k`.
pub fn attention_scores_backward(q: &Tensor, k: &Tensor, d_output: &Tensor) -> (Tensor, Tensor) {
  let d_scores_unscaled = Tensor::scale_backward(d_output, 1.0 / (q.dim(1) as f32).sqrt());
  let (d_q, d_kt) = Tensor::matmul_backward(q, &k.transpose(), &d_scores_unscaled);
  let d_k = Tensor::transpose_backward(&d_kt);
  (d_q, d_k)
}

/// Gradient of `causal_mask` with respect to its input `scores`.
///
/// Forward replaces every above-diagonal entry (`col > row`) with
/// `-infinity`. A constant has zero derivative with respect to the original
/// input, so the gradient flowing back through those positions is `0`.
/// Entries on or below the diagonal were a pass-through (derivative `1`), so
/// their upstream gradient flows through unchanged.
///
/// In short: **zero out the above-diagonal entries of `d_output`, pass the
/// rest through.**
///
/// - `d_output`: upstream gradient `dL/d(masked)`, shape `[seq_len, seq_len]`.
///
/// Returns `d_scores` with the same shape.
pub fn causal_mask_backward(d_output: &Tensor) -> Tensor {
  apply_causal_mask(d_output, 0.0)
}

fn apply_causal_mask(input: &Tensor, val: f32) -> Tensor {
  let mut masked = input.clone();
  for row_idx in 0..input.shape()[0] {
    for col_idx in 0..input.shape()[1] {
      if col_idx > row_idx {
        masked.set(&[row_idx, col_idx], val);
      }
    }
  }
  masked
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
    let output = input.softmax();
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
    let output = input.softmax();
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
    let output = input.softmax();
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

  /// Build a small, fully-populated MHA with arbitrary-looking (but
  /// deterministic) weights. d_model=4, num_heads=2, so d_k=2 per head.
  fn fixture_mha() -> MultiHeadAttention {
    let mut mha = MultiHeadAttention::new(4, 2);
    mha.w_q = Tensor::new(
      vec![
        0.1, -0.2, 0.3, 0.4, //
        -0.5, 0.6, -0.7, 0.8, //
        0.9, -1.0, 1.1, -1.2, //
        0.2, 0.3, -0.4, 0.5,
      ],
      vec![4, 4],
    );
    mha.w_k = Tensor::new(
      vec![
        0.3, 0.7, -0.1, 0.2, //
        -0.4, 0.5, 0.9, -0.6, //
        0.8, -0.3, 0.4, 1.0, //
        -0.7, 0.1, -0.5, 0.6,
      ],
      vec![4, 4],
    );
    mha.w_v = Tensor::new(
      vec![
        -0.2, 0.5, 0.1, 0.8, //
        0.7, -0.4, 0.6, -0.3, //
        0.3, 0.9, -0.8, 0.2, //
        -0.6, 0.4, 0.5, -0.1,
      ],
      vec![4, 4],
    );
    mha.w_o = Tensor::new(
      vec![
        0.4, -0.3, 0.2, 0.1, //
        -0.5, 0.6, -0.7, 0.8, //
        0.9, -0.2, 0.3, -0.4, //
        0.1, 0.5, -0.6, 0.7,
      ],
      vec![4, 4],
    );
    mha
  }

  #[test]
  fn test_mha_backward_d_input_matches_numerical_gradient() {
    // 3 tokens, d_model=4, num_heads=2. Scalar loss = sum(d_output * forward(input)).
    let mha = fixture_mha();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, 0.3, //
        0.3, 1.2, -0.8, 0.6, //
        -0.4, 0.6, 0.9, -0.5,
      ],
      vec![3, 4],
    );

    let (d_input, _, _, _, _) = mha.backward(&input, &d_output);

    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |x: &Tensor| -> f32 {
      let y = mha_ref.forward(x);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&input, loss_fn);

    assert_eq!(d_input.shape(), &[3, 4]);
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
  fn test_mha_backward_d_w_q_matches_numerical_gradient() {
    let mha = fixture_mha();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, 0.3, //
        0.3, 1.2, -0.8, 0.6, //
        -0.4, 0.6, 0.9, -0.5,
      ],
      vec![3, 4],
    );

    let (_, d_w_q, _, _, _) = mha.backward(&input, &d_output);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_q: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      let y = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&mha.w_q, loss_fn);

    assert_eq!(d_w_q.shape(), &[4, 4]);
    for (got, want) in d_w_q.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_w_q mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn test_mha_backward_d_w_k_matches_numerical_gradient() {
    let mha = fixture_mha();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, 0.3, //
        0.3, 1.2, -0.8, 0.6, //
        -0.4, 0.6, 0.9, -0.5,
      ],
      vec![3, 4],
    );

    let (_, _, d_w_k, _, _) = mha.backward(&input, &d_output);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_k: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      let y = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&mha.w_k, loss_fn);

    assert_eq!(d_w_k.shape(), &[4, 4]);
    for (got, want) in d_w_k.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_w_k mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn test_mha_backward_d_w_v_matches_numerical_gradient() {
    let mha = fixture_mha();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, 0.3, //
        0.3, 1.2, -0.8, 0.6, //
        -0.4, 0.6, 0.9, -0.5,
      ],
      vec![3, 4],
    );

    let (_, _, _, d_w_v, _) = mha.backward(&input, &d_output);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_v: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      let y = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&mha.w_v, loss_fn);

    assert_eq!(d_w_v.shape(), &[4, 4]);
    for (got, want) in d_w_v.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_w_v mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn test_mha_backward_d_w_o_matches_numerical_gradient() {
    let mha = fixture_mha();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, 0.3, //
        0.3, 1.2, -0.8, 0.6, //
        -0.4, 0.6, 0.9, -0.5,
      ],
      vec![3, 4],
    );

    let (_, _, _, _, d_w_o) = mha.backward(&input, &d_output);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_o: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = w_o.clone();
      let y = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&mha.w_o, loss_fn);

    assert_eq!(d_w_o.shape(), &[4, 4]);
    for (got, want) in d_w_o.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_w_o mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn test_attention_backward_matches_numerical_gradient() {
    // Same scalar-loss trick, now for single-head `attention(q, k, v)`.
    // Shapes: seq_len=3, d_k=d_v=4.
    let q = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let k = Tensor::new(
      vec![
        0.2, 0.8, -0.6, 1.0, //
        -1.2, 0.4, 0.9, -0.5, //
        0.7, -0.3, 0.1, 0.6,
      ],
      vec![3, 4],
    );
    let v = Tensor::new(
      vec![
        1.0, 0.5, -0.2, 0.8, //
        -0.3, 0.7, 0.4, -0.1, //
        0.6, -0.4, 1.1, 0.2,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, 0.3, //
        0.3, 1.2, -0.8, 0.6, //
        -0.4, 0.6, 0.9, -0.5,
      ],
      vec![3, 4],
    );

    let (d_q, d_k, d_v) = attention_backward(&q, &k, &v, &d_output);

    let k_ref = &k;
    let v_ref = &v;
    let q_ref = &q;
    let d_output_ref = &d_output;
    let loss_q = |q_probe: &Tensor| -> f32 {
      let y = attention(q_probe, k_ref, v_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let loss_k = |k_probe: &Tensor| -> f32 {
      let y = attention(q_ref, k_probe, v_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let loss_v = |v_probe: &Tensor| -> f32 {
      let y = attention(q_ref, k_ref, v_probe);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let num_d_q = crate::test_utils::numerical_gradient(&q, loss_q);
    let num_d_k = crate::test_utils::numerical_gradient(&k, loss_k);
    let num_d_v = crate::test_utils::numerical_gradient(&v, loss_v);

    assert_eq!(d_q.shape(), &[3, 4]);
    assert_eq!(d_k.shape(), &[3, 4]);
    assert_eq!(d_v.shape(), &[3, 4]);
    for (got, want) in d_q.data().iter().zip(num_d_q.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_q mismatch: got {}, want {}",
        got,
        want
      );
    }
    for (got, want) in d_k.data().iter().zip(num_d_k.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_k mismatch: got {}, want {}",
        got,
        want
      );
    }
    for (got, want) in d_v.data().iter().zip(num_d_v.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_v mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn test_attention_scores_backward_matches_numerical_gradient() {
    // Same scalar-loss trick as the FFN tests: pick a fixed `d_output`, define
    // L = sum(d_output * attention_scores(q, k)), and compare analytic grads
    // against numerical grads.
    //
    // Shapes: seq_len=3, d_k=4
    let q = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    let k = Tensor::new(
      vec![
        0.2, 0.8, -0.6, 1.0, //
        -1.2, 0.4, 0.9, -0.5, //
        0.7, -0.3, 0.1, 0.6,
      ],
      vec![3, 4],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, 0.5, //
        0.3, 1.2, -0.8, //
        -0.4, 0.6, 0.9,
      ],
      vec![3, 3],
    );

    let (d_q, d_k) = attention_scores_backward(&q, &k, &d_output);

    let k_ref = &k;
    let d_output_ref = &d_output;
    let loss_q = |q_probe: &Tensor| -> f32 {
      let y = attention_scores(q_probe, k_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let num_d_q = crate::test_utils::numerical_gradient(&q, loss_q);

    let q_ref = &q;
    let loss_k = |k_probe: &Tensor| -> f32 {
      let y = attention_scores(q_ref, k_probe);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let num_d_k = crate::test_utils::numerical_gradient(&k, loss_k);

    assert_eq!(d_q.shape(), &[3, 4]);
    assert_eq!(d_k.shape(), &[3, 4]);
    for (got, want) in d_q.data().iter().zip(num_d_q.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_q mismatch: got {}, want {}",
        got,
        want
      );
    }
    for (got, want) in d_k.data().iter().zip(num_d_k.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_k mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn test_causal_mask_backward_zeros_above_diagonal() {
    // Pretend the upstream loss gave us this gradient with respect to the
    // masked scores:
    //
    //   d_output = [[ 1,  2,  3],
    //               [ 4,  5,  6],
    //               [ 7,  8,  9]]     (shape [3, 3])
    //
    // Forward set positions where `col > row` to -infinity, so their local
    // derivative is zero and no gradient should flow back through them.
    // Everywhere else (on or below the diagonal) is identity.
    //
    //   d_scores = [[ 1,  0,  0],
    //               [ 4,  5,  0],
    //               [ 7,  8,  9]]
    let d_output = Tensor::new(
      vec![
        1.0, 2.0, 3.0, //
        4.0, 5.0, 6.0, //
        7.0, 8.0, 9.0,
      ],
      vec![3, 3],
    );
    let d_scores = causal_mask_backward(&d_output);
    assert_eq!(d_scores.shape(), &[3, 3]);
    assert_eq!(
      d_scores.data(),
      &[
        1.0, 0.0, 0.0, //
        4.0, 5.0, 0.0, //
        7.0, 8.0, 9.0,
      ]
    );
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
