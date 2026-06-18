use crate::layer_norm::{LayerNorm, LayerNormCache};
use crate::tensor::Tensor;

/// Activations stashed by `attention` for `attention_backward` to consume.
///
/// `attention_backward` currently recomputes scores → mask → softmax to
/// rebuild the per-row attention weights, then feeds them to
/// `softmax_backward`. That softmax pass is the only intermediate from
/// the forward path that backward actually *needs* — `causal_mask_backward`
/// takes no forward inputs, and `attention_scores_backward` only reads
/// `q`/`k`, which the caller already has.
///
/// So the cache holds exactly one thing: the post-softmax weights.
pub struct AttentionCache {
  weights: Tensor,
}

impl AttentionCache {
  /// Mean Shannon entropy (in nats) across query rows of this head's
  /// post-softmax attention weights.
  ///
  /// `weights` is `[seq_len, seq_len]`. Each row is the distribution
  /// over keys for one query position. Causal masking forces upper-
  /// triangle entries to zero post-softmax, and `0 * log(0)` is taken
  /// as 0 (the standard convention from the limit `lim_{x→0+} x ln x = 0`).
  ///
  /// Low entropy = sharp attention (a few keys dominate). High entropy
  /// = diffuse attention (uniform-ish over allowed positions). Tracking
  /// this over training surfaces "attention-circuit emergence": layers
  /// typically start near uniform and sharpen as features form.
  pub fn mean_entropy(&self) -> f32 {
    let seq_len = self.weights.shape[0];
    let mut total = 0.0f32;
    for row in 0..seq_len {
      let start = row * seq_len;
      let mut h = 0.0f32;
      for &p in &self.weights.data[start..start + seq_len] {
        if p > 0.0 {
          h -= p * p.ln();
        }
      }
      total += h;
    }
    total / seq_len as f32
  }
}

/// Activations stashed by `MultiHeadAttention::forward` for `backward`.
///
/// MHA's backward currently recomputes everything its forward does:
///   - the three full-width projections `q = input @ w_q`, `k = input @ w_k`,
///     `v = input @ w_v`,
///   - and the per-head `attention(h_q, h_k, h_v)` calls (each of which
///     itself recomputes scores → mask → softmax via its own
///     `AttentionCache` story).
///
/// Cache holds:
///   - the three full-width projections (so backward skips the
///     `input @ w_*` matmuls), and
///   - one `AttentionCache` per head (composing the leaf-leaf cache from
///     `attention()` so backward skips the per-head recompute too).
pub struct MultiHeadAttentionCache {
  q: Tensor,
  k: Tensor,
  v: Tensor,
  head_caches: Vec<AttentionCache>,
  out_concat: Tensor,
  qk_ln_q: Vec<LayerNormCache>,
  qk_ln_k: Vec<LayerNormCache>,
  // Post-LN h_q / h_k per head — the actual operands of `Q·K^T` at
  // forward time. `attention_backward` needs these (not pre-LN slices)
  // to compute gradients consistent with the forward pass.
  qk_ln_q_out: Vec<Tensor>,
  qk_ln_k_out: Vec<Tensor>,
}

impl MultiHeadAttentionCache {
  /// Mean entropy (in nats) over heads of this MHA layer. Each head's
  /// own row-mean is averaged; equal weight per head.
  pub fn mean_entropy(&self) -> f32 {
    let n = self.head_caches.len() as f32;
    self
      .head_caches
      .iter()
      .map(|c| c.mean_entropy())
      .sum::<f32>()
      / n
  }
}

#[derive(serde::Serialize, serde::Deserialize)]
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
  // QK-LayerNorm (Dehghani et al. ViT-22B; Zhai et al. "Stabilizing Transformer
  // Training by Preventing Attention Entropy Collapse").
  pub qk_ln_q: Vec<LayerNorm>,
  pub qk_ln_k: Vec<LayerNorm>,
}

/// Gradients returned by `MultiHeadAttention::backward`. Replaces the
/// previous 5-tuple now that QK-LN adds per-head γ/β parameters whose
/// gradients also need to be reported back out for the optimizer.
///
/// Fields you need to populate (the failing test references each):
///   - `d_input: Tensor`                        — gradient w.r.t. block input
///   - `d_w_q, d_w_k, d_w_v, d_w_o: Tensor`     — the four projection grads
///   - `d_qk_ln_q_gammas: Vec<Tensor>`          — one per head, shape [d_k]
///   - `d_qk_ln_q_betas:  Vec<Tensor>`          — one per head, shape [d_k]
///   - `d_qk_ln_k_gammas: Vec<Tensor>`          — one per head, shape [d_k]
///   - `d_qk_ln_k_betas:  Vec<Tensor>`          — one per head, shape [d_k]
///
/// The Vecs are length `num_heads` and indexed in the same head order
/// the forward loop visits.
pub struct MhaGrads {
  pub d_input: Tensor,
  pub d_w_q: Tensor,
  pub d_w_k: Tensor,
  pub d_w_v: Tensor,
  pub d_w_o: Tensor,
  pub d_qk_ln_q_gammas: Vec<Tensor>,
  pub d_qk_ln_q_betas: Vec<Tensor>,
  pub d_qk_ln_k_gammas: Vec<Tensor>,
  pub d_qk_ln_k_betas: Vec<Tensor>,
}

impl MultiHeadAttention {
  /// Create a new multi-head attention module.
  /// `d_model` is the full embedding dimension.
  /// `num_heads` is how many attention heads to split into.
  /// d_model must be divisible by num_heads.
  pub fn new(d_model: usize, num_heads: usize) -> Self {
    assert!(d_model % num_heads == 0);
    // DROP-IN: also build `num_heads` LayerNorms (each of dim `d_model /
    // num_heads = d_k`) for the QK-LN Q-path and another `num_heads` for
    // the K-path. `LayerNorm::new(d_k)` gives γ=1, β=0 — the identity
    // init, which is exactly what we want (model starts behaving like
    // pre-QK-LN and learns to deviate only if loss-gradients justify it).
    MultiHeadAttention {
      w_q: Tensor::zeros(vec![d_model, d_model]),
      w_k: Tensor::zeros(vec![d_model, d_model]),
      w_v: Tensor::zeros(vec![d_model, d_model]),
      w_o: Tensor::zeros(vec![d_model, d_model]),
      qk_ln_q: vec![LayerNorm::new(d_model / num_heads); num_heads],
      qk_ln_k: vec![LayerNorm::new(d_model / num_heads); num_heads],
      num_heads,
    }
  }

  /// Run multi-head attention on input of shape [seq_len, d_model].
  /// Returns the output `[seq_len, d_model]` and a `MultiHeadAttentionCache`
  /// holding intermediates `backward` will consume — see the cache's
  /// docs for what to stash.
  pub fn forward(&self, input: &Tensor) -> (Tensor, MultiHeadAttentionCache) {
    // 1. Project input into Q, K, V (matmul with weight matrices)

    // Q = what each token "wants/is looking for" (pronoun might "want" most recent person noun)
    //     a verb might be "looking for" it's subject
    let q = input.matmul(&self.w_q);

    // K = what each token "advertises/SERP" to other tokens queries, to answer if it matches
    //     "Bob" might advertise 'I'm a singular masculine person noun' in a way that it
    //     connects with a pronoun looking for (Q) an antecedent
    let k = input.matmul(&self.w_k);

    // V = "value" provided if another token attends to a token, the substantive "content" of
    //      what is known, and encoded
    let v = input.matmul(&self.w_v);
    let mut outputs = Vec::with_capacity(self.num_heads);
    let mut head_caches = Vec::with_capacity(self.num_heads);
    let mut qk_ln_q = Vec::with_capacity(self.num_heads);
    let mut qk_ln_k = Vec::with_capacity(self.num_heads);
    let mut qk_ln_q_out = Vec::with_capacity(self.num_heads);
    let mut qk_ln_k_out = Vec::with_capacity(self.num_heads);

    // 2. Split each into per-head chunks (slice_cols)
    // slicing is across dimensions of the tokens, every individual head
    // sees the full sequence of tokens, but only some N sized window of
    // the dimensions of each token, allowing attention heads to naturally specialize
    let d_k = self.w_q.dim(0) / self.num_heads;
    for head_idx in 0..self.num_heads {
      let start = head_idx * d_k;
      let end = start + d_k;
      let h_q = q.slice_cols(start, end);
      let h_k = k.slice_cols(start, end);
      let h_v = v.slice_cols(start, end);

      let (h_q, qk_ln_q_cache) = self.qk_ln_q[head_idx].forward(&h_q);
      let (h_k, qk_ln_k_cache) = self.qk_ln_k[head_idx].forward(&h_k);
      qk_ln_q.push(qk_ln_q_cache);
      qk_ln_k.push(qk_ln_k_cache);
      qk_ln_q_out.push(h_q.clone());
      qk_ln_k_out.push(h_k.clone());

      // 3. Run single-head attention on each head
      let (h_out, h_cache) = attention(&h_q, &h_k, &h_v);
      outputs.push(h_out);
      head_caches.push(h_cache);
    }
    // 4. Concatenate the head outputs
    let out_concat = Tensor::concat_cols(&outputs);
    // 5. Multiply by W_O (learned)
    // this allows the model to mix together the attention heads unique specialties
    let output = out_concat.matmul(&self.w_o);
    (
      output,
      MultiHeadAttentionCache {
        k,
        q,
        v,
        head_caches,
        out_concat,
        qk_ln_q,
        qk_ln_k,
        qk_ln_q_out,
        qk_ln_k_out,
      },
    )
  }

  /// Gradient of `MultiHeadAttention::forward` with respect to its inputs
  /// and parameters.
  ///
  /// `_cache` is the `MultiHeadAttentionCache` returned by the matching
  /// `forward` — threaded through here for the signature but **not yet
  /// read** (the recompute below still wins). The next increment swaps the
  /// recompute for the cache and renames this to `cache`.
  ///
  /// Returns `(d_input, d_w_q, d_w_k, d_w_v, d_w_o)`.
  pub fn backward(
    &self,
    input: &Tensor,
    d_output: &Tensor,
    cache: &MultiHeadAttentionCache,
  ) -> MhaGrads {
    // 1. Undo `concat @ W_o` with `matmul_backward` → `d_concat, d_w_o`.
    let (d_concat, d_w_o) = Tensor::matmul_backward(&cache.out_concat, &self.w_o, d_output);

    // 2. Undo `concat_cols` with `concat_cols_backward` → `Vec<d_h_out>`.
    let d_k = self.w_q.dim(0) / self.num_heads;
    let d_h_outs = Tensor::concat_cols_backward(&d_concat, &vec![d_k; self.num_heads]);

    // 3. Loop per head. Reverse-order of forward: attention → LN → slice.
    //    So in backward: attention_backward first (consuming post-LN h_q/h_k
    //    stashed in cache), then chain through each head's LN.backward to
    //    convert post-LN grads into pre-LN grads, harvesting γ/β grads.
    let mut d_h_qs = Vec::with_capacity(self.num_heads);
    let mut d_h_ks = Vec::with_capacity(self.num_heads);
    let mut d_h_vs = Vec::with_capacity(self.num_heads);
    let mut d_qk_ln_q_gammas = Vec::with_capacity(self.num_heads);
    let mut d_qk_ln_q_betas = Vec::with_capacity(self.num_heads);
    let mut d_qk_ln_k_gammas = Vec::with_capacity(self.num_heads);
    let mut d_qk_ln_k_betas = Vec::with_capacity(self.num_heads);
    for head_idx in 0..self.num_heads {
      let start = head_idx * d_k;
      let end = start + d_k;
      let h_v = cache.v.slice_cols(start, end);
      let (d_h_q_post_ln, d_h_k_post_ln, d_h_v) = attention_backward(
        &cache.qk_ln_q_out[head_idx],
        &cache.qk_ln_k_out[head_idx],
        &h_v,
        &d_h_outs[head_idx],
        &cache.head_caches[head_idx],
      );
      let (d_h_q_pre_ln, d_gamma_q, d_beta_q) = self.qk_ln_q[head_idx]
        .backward(&d_h_q_post_ln, &cache.qk_ln_q[head_idx]);
      let (d_h_k_pre_ln, d_gamma_k, d_beta_k) = self.qk_ln_k[head_idx]
        .backward(&d_h_k_post_ln, &cache.qk_ln_k[head_idx]);
      d_h_qs.push(d_h_q_pre_ln);
      d_h_ks.push(d_h_k_pre_ln);
      d_h_vs.push(d_h_v);
      d_qk_ln_q_gammas.push(d_gamma_q);
      d_qk_ln_q_betas.push(d_beta_q);
      d_qk_ln_k_gammas.push(d_gamma_k);
      d_qk_ln_k_betas.push(d_beta_k);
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

    MhaGrads {
      d_input,
      d_w_q,
      d_w_k,
      d_w_v,
      d_w_o,
      d_qk_ln_q_gammas,
      d_qk_ln_q_betas,
      d_qk_ln_k_gammas,
      d_qk_ln_k_betas,
    }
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
/// Returns the output `[seq_len, d_v]` and an `AttentionCache` holding the
/// intermediate(s) `attention_backward` needs (see `AttentionCache` docs).
pub fn attention(q: &Tensor, k: &Tensor, v: &Tensor) -> (Tensor, AttentionCache) {
  let scores = attention_scores(q, k);
  let masked = causal_mask(&scores);
  let weights = masked.softmax();
  let output = weights.matmul(v);
  (output, AttentionCache { weights })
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
/// - `_cache`:      the `AttentionCache` returned by the matching `forward` —
///   threaded through here for the signature but **not yet read** (the
///   recompute below still wins). The next increment swaps the recompute
///   for `cache.weights` and renames this to `cache`.
///
/// Returns `(d_q, d_k, d_v)`.
pub fn attention_backward(
  q: &Tensor,
  k: &Tensor,
  v: &Tensor,
  d_output: &Tensor,
  cache: &AttentionCache,
) -> (Tensor, Tensor, Tensor) {
  // 1. Undo `weights @ v` with `matmul_backward` → `(d_weights, d_v)`.
  let (d_weights, d_v) = Tensor::matmul_backward(&cache.weights, v, d_output);
  // 2. Undo `masked.softmax()` with `softmax_backward` → `d_masked`.
  let d_masked = Tensor::softmax_backward(&cache.weights, &d_weights);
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

  /// First step of `MultiHeadAttention` activation caching. MHA::backward
  /// currently recomputes everything its forward does — the three full-width
  /// `input @ w_*` projections AND every per-head `attention()` call. We
  /// want `forward` to stash both:
  ///
  ///   - the q, k, v projections (so backward skips the matmuls), and
  ///   - one `AttentionCache` per head (composing the leaf-leaf cache).
  ///
  /// This test only checks that `forward` populates the cache. The next
  /// test will swap `backward` to read from it.
  ///
  /// Reference q/k/v are recomputed inline (just `input @ w_*`) so the
  /// assertion is independent of MHA's internal head-splitting logic.
  #[test]
  fn mha_forward_returns_cache_with_projections_and_head_caches() {
    // 3 tokens, d_model=4, num_heads=2 (so per-head d_k=2).
    let mha = fixture_mha();
    let input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );

    let (_output, cache) = mha.forward(&input);

    // Cache should hold the three full-width projections.
    let expected_q = input.matmul(&mha.w_q);
    let expected_k = input.matmul(&mha.w_k);
    let expected_v = input.matmul(&mha.w_v);

    assert_eq!(cache.q.shape(), &[3, 4]);
    assert_eq!(cache.k.shape(), &[3, 4]);
    assert_eq!(cache.v.shape(), &[3, 4]);
    for (i, (a, e)) in cache.q.data().iter().zip(expected_q.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-5,
        "cache.q[{i}]: actual={a}, expected={e}"
      );
    }
    for (i, (a, e)) in cache.k.data().iter().zip(expected_k.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-5,
        "cache.k[{i}]: actual={a}, expected={e}"
      );
    }
    for (i, (a, e)) in cache.v.data().iter().zip(expected_v.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-5,
        "cache.v[{i}]: actual={a}, expected={e}"
      );
    }

    // And one AttentionCache per head — each holding [seq_len, seq_len] weights.
    assert_eq!(cache.head_caches.len(), 2);
    assert_eq!(cache.head_caches[0].weights.shape(), &[3, 3]);
    assert_eq!(cache.head_caches[1].weights.shape(), &[3, 3]);
  }

  /// Drives the second half of MHA caching: `backward` should read from
  /// `cache` instead of recomputing the three `input @ w_*` projections
  /// and the per-head `attention()` calls.
  ///
  /// Same "bogus input + real cache" trick as before. After the swap,
  /// some gradients become input-independent and some don't:
  ///
  /// - `d_w_q`, `d_w_k`, `d_w_v` still use `input` directly
  ///   (`d_w_x = input^T @ d_x`) → these *will* differ with bogus input.
  ///   Don't assert on them.
  /// - `d_input` is the sum of `d_x @ w_x^T` for x in {q,k,v}. Each `d_x`
  ///   is built from cache (after swap) → input-independent → MATCHES reference.
  /// - `d_w_o = concat^T @ d_output`. After swap, `concat` is built from
  ///   cached intermediates (either cached directly or recomputed from
  ///   `cache.head_caches[i].weights @ cache.v.slice_cols(...)`), so it's
  ///   input-independent → MATCHES reference.
  ///
  /// Before the swap: both `d_input` and `d_w_o` flow through the
  /// recomputed projections from bogus input → both differ from reference.
  #[test]
  fn mha_backward_reads_cache_not_recomputed_inputs() {
    let mha = fixture_mha();
    let real_input = Tensor::new(
      vec![
        0.5, -1.0, 2.0, 0.3, //
        -0.3, 0.7, 1.5, -0.9, //
        1.1, 0.2, -0.4, 0.8,
      ],
      vec![3, 4],
    );
    // Same shape, dramatically different values — would yield very
    // different projections / weights if backward recomputed from this.
    let bogus_input = Tensor::new(
      vec![
        9.0, 9.0, 9.0, 9.0, //
        -9.0, -9.0, -9.0, -9.0, //
        9.0, -9.0, 9.0, -9.0,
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

    // Cache built from real input.
    let (_, cache) = mha.forward(&real_input);

    // Reference: real input + real cache.
    let MhaGrads {
      d_input: ref_d_input,
      d_w_o: ref_d_w_o,
      ..
    } = mha.backward(&real_input, &d_output, &cache);

    // Mismatched: bogus input + real cache.
    let MhaGrads {
      d_input: actual_d_input,
      d_w_o: actual_d_w_o,
      ..
    } = mha.backward(&bogus_input, &d_output, &cache);

    // d_input flows through cache-derived d_q/d_k/d_v → independent of input.
    assert_eq!(actual_d_input.shape(), ref_d_input.shape());
    for (i, (a, e)) in actual_d_input
      .data()
      .iter()
      .zip(ref_d_input.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-4,
        "d_input[{i}]: actual={a}, expected={e} — backward must read cache, not recompute from input"
      );
    }

    // d_w_o flows through cache-derived concat → independent of input.
    assert_eq!(actual_d_w_o.shape(), ref_d_w_o.shape());
    for (i, (a, e)) in actual_d_w_o.data().iter().zip(ref_d_w_o.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-4,
        "d_w_o[{i}]: actual={a}, expected={e} — backward must read cache, not recompute from input"
      );
    }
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

    let (_, cache) = mha.forward(&input);
    let MhaGrads { d_input, .. } = mha.backward(&input, &d_output, &cache);

    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |x: &Tensor| -> f32 {
      let (y, _) = mha_ref.forward(x);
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

    let (_, cache) = mha.forward(&input);
    let MhaGrads { d_w_q, .. } = mha.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_q: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      let (y, _) = probe.forward(input_ref);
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

    let (_, cache) = mha.forward(&input);
    let MhaGrads { d_w_k, .. } = mha.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_k: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      let (y, _) = probe.forward(input_ref);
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

    let (_, cache) = mha.forward(&input);
    let MhaGrads { d_w_v, .. } = mha.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_v: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      let (y, _) = probe.forward(input_ref);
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

    let (_, cache) = mha.forward(&input);
    let MhaGrads { d_w_o, .. } = mha.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |w_o: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = w_o.clone();
      let (y, _) = probe.forward(input_ref);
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

  /// Numerical gradient check for `d_qk_ln_q_gammas[0]` — the gradient
  /// of head-0's QK-LN Q-side `gamma` parameter. This is the *new*
  /// surface area the QK-LN backward must produce; the existing
  /// `d_input`/`d_w_q`/`d_w_k` checks (currently red after the forward
  /// wire-in) will also flip back to green once backward correctly
  /// chains `LayerNorm::backward` per head.
  ///
  /// Non-identity `gamma` is loaded into both heads so the gradient is
  /// substantive (γ=1 everywhere makes ∂loss/∂γ small and the test
  /// less discriminating).
  ///
  /// ── Forcing function: this test won't compile until you land ──
  ///
  /// 1. **Populate `MhaGrads`** (above) with the 9 fields listed in its
  ///    docstring.
  ///
  /// 2. **Change `MHA::backward`'s return type** from the 5-tuple to
  ///    `MhaGrads`. Inside the per-head loop, after `attention_backward`
  ///    produces `d_h_q`/`d_h_k` (treat these as gradients w.r.t. the
  ///    *post-LN* tensors), feed each through the matching LN:
  ///
  ///    ```ignore
  ///    let (d_h_q_pre_ln, d_gamma_q, d_beta_q) =
  ///        self.qk_ln_q[head_idx].backward(&d_h_q, &cache.qk_ln_q_caches[head_idx]);
  ///    let (d_h_k_pre_ln, d_gamma_k, d_beta_k) =
  ///        self.qk_ln_k[head_idx].backward(&d_h_k, &cache.qk_ln_k_caches[head_idx]);
  ///    ```
  ///
  ///    `d_h_q_pre_ln` / `d_h_k_pre_ln` are what flow into the existing
  ///    `slice_cols_backward` → `matmul_backward(input, w_*)` chain.
  ///
  /// 3. **Cache plumbing**: this also needs `qk_ln_q_caches` and
  ///    `qk_ln_k_caches: Vec<LayerNormCache>` fields on
  ///    `MultiHeadAttentionCache` — populate them in forward (you're
  ///    currently `_`-discarding the LN caches).
  ///
  /// 4. **Migration** (mechanical):
  ///    - `attention_backward` still wants post-LN `h_q`/`h_k` as its
  ///      `q`/`k` arguments — stash those in `MultiHeadAttentionCache`
  ///      too, OR recompute via `LN.forward(cache.q.slice_cols(...))`.
  ///    - Update the 5 existing `test_mha_backward_d_*` destructure
  ///      patterns (`let (_, d_w_q, _, _, _) = ...` → `let grads = ...; grads.d_w_q`).
  ///    - Update `TransformerBlock::backward` where it calls
  ///      `MHA::backward` (same pattern shift).
  ///
  /// After all of the above lands, the existing d_input/d_w_q/d_w_k
  /// numerical checks (currently failing) will also pass — they pin
  /// that the LN backward correctly chains into the rest of MHA backward.
  #[test]
  fn test_mha_backward_d_qk_ln_q_gamma_matches_numerical_gradient() {
    let mut mha = fixture_mha();
    // d_k = 4 / 2 = 2. Set non-identity γ so the gradient is meaningful.
    mha.qk_ln_q[0].gamma = Tensor::new(vec![1.3, -0.7], vec![2]);
    mha.qk_ln_q[1].gamma = Tensor::new(vec![0.5, 1.1], vec![2]);
    mha.qk_ln_k[0].gamma = Tensor::new(vec![-0.4, 1.2], vec![2]);
    mha.qk_ln_k[1].gamma = Tensor::new(vec![0.8, -0.6], vec![2]);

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

    let (_, cache) = mha.forward(&input);
    let grads = mha.backward(&input, &d_output, &cache);

    let input_ref = &input;
    let d_output_ref = &d_output;
    let mha_ref = &mha;
    let loss_fn = |gamma_q_0: &Tensor| -> f32 {
      let mut probe = MultiHeadAttention::new(4, 2);
      probe.w_q = mha_ref.w_q.clone();
      probe.w_k = mha_ref.w_k.clone();
      probe.w_v = mha_ref.w_v.clone();
      probe.w_o = mha_ref.w_o.clone();
      probe.qk_ln_q = mha_ref.qk_ln_q.clone();
      probe.qk_ln_k = mha_ref.qk_ln_k.clone();
      probe.qk_ln_q[0].gamma = gamma_q_0.clone();
      let (y, _) = probe.forward(input_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&mha.qk_ln_q[0].gamma, loss_fn);

    assert_eq!(grads.d_qk_ln_q_gammas[0].shape(), &[2]);
    assert_eq!(grads.d_qk_ln_q_gammas[0].shape(), numerical.shape());
    for (got, want) in grads.d_qk_ln_q_gammas[0]
      .data()
      .iter()
      .zip(numerical.data())
    {
      assert!(
        (got - want).abs() < 1e-2,
        "d_qk_ln_q_gammas[0] mismatch: got {}, want {}",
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

    let (_, cache) = attention(&q, &k, &v);
    let (d_q, d_k, d_v) = attention_backward(&q, &k, &v, &d_output, &cache);

    let k_ref = &k;
    let v_ref = &v;
    let q_ref = &q;
    let d_output_ref = &d_output;
    let loss_q = |q_probe: &Tensor| -> f32 {
      let (y, _) = attention(q_probe, k_ref, v_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let loss_k = |k_probe: &Tensor| -> f32 {
      let (y, _) = attention(q_ref, k_probe, v_ref);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let loss_v = |v_probe: &Tensor| -> f32 {
      let (y, _) = attention(q_ref, k_ref, v_probe);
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

  /// First step of attention activation caching. The standalone `attention()`
  /// function recomputes scores → mask → softmax inside `attention_backward`
  /// just to rebuild the per-row attention weights. We want `forward` to
  /// stash those weights in an `AttentionCache` so `backward` can read them.
  ///
  /// This test only checks that `forward` populates the cache. The next
  /// test will swap `attention_backward` to read from it.
  ///
  /// Setup picks Q = K with identical rows so causal-masked softmax has
  /// easy-to-predict uniform-over-allowed-positions weights:
  ///   row 0: [1.0, 0.0, 0.0]   (only attend to self)
  ///   row 1: [0.5, 0.5, 0.0]   (uniform over positions 0, 1)
  ///   row 2: [1/3, 1/3, 1/3]   (uniform over all 3)
  ///
  /// Drives the second half of `attention()` caching: `attention_backward`
  /// should read `cache.weights` instead of recomputing scores → mask →
  /// softmax internally.
  ///
  /// Trick: after the swap, `attention_backward` no longer uses `q` and `k`
  /// to rebuild `weights` — they only appear inside
  /// `attention_scores_backward` (the d_q / d_k path). So if we pass
  /// **bogus q+k** but **real v + real cache**:
  ///
  /// - `d_v = matmul_backward(cache.weights, v, d_output)` is independent
  ///   of q, k → **matches reference** (built from real q, k, v).
  /// - `d_q`, `d_k` still depend on bogus q+k via `attention_scores_backward`
  ///   → will differ. Don't assert on them.
  ///
  /// Before the swap, the recompute would build `weights` from bogus q+k
  /// → wrong weights → wrong `d_v`. So `d_v` is the canary that proves the
  /// recompute is gone and the cache is being read.
  ///
  /// (After the swap, the doc-comment paragraph about `_cache` being "not
  /// yet read" is stale and should be deleted; rename `_cache` → `cache`.)
  #[test]
  fn attention_backward_reads_weights_from_cache_not_recomputed() {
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

    // Real forward → cache built from real q/k/v.
    let (_, cache) = attention(&q, &k, &v);

    // Reference: backward called with everything real.
    let (_, _, ref_d_v) = attention_backward(&q, &k, &v, &d_output, &cache);

    // Mismatched: bogus q+k (same shapes, different values), real v + real cache.
    let bogus_q = Tensor::new(
      vec![
        9.0, 9.0, 9.0, 9.0, //
        9.0, 9.0, 9.0, 9.0, //
        9.0, 9.0, 9.0, 9.0,
      ],
      vec![3, 4],
    );
    let bogus_k = Tensor::new(
      vec![
        -9.0, -9.0, -9.0, -9.0, //
        -9.0, -9.0, -9.0, -9.0, //
        -9.0, -9.0, -9.0, -9.0,
      ],
      vec![3, 4],
    );
    let (_, _, actual_d_v) = attention_backward(&bogus_q, &bogus_k, &v, &d_output, &cache);

    // d_v depends only on cache.weights and v (both real), not on q or k.
    // So bogus q+k must not affect it — which is only true if backward reads
    // cache.weights instead of recomputing weights from q, k.
    assert_eq!(actual_d_v.shape(), ref_d_v.shape());
    for (i, (a, e)) in actual_d_v.data().iter().zip(ref_d_v.data()).enumerate() {
      assert!(
        (a - e).abs() < 1e-5,
        "d_v[{i}]: actual={a}, expected={e} — backward must read cache.weights, not recompute"
      );
    }
  }

  #[test]
  fn attention_forward_returns_cache_with_weights() {
    // 3 tokens, d_k = d_v = 2. All Q rows equal → all Q·K scores equal
    // → softmax yields uniform within each row's causal-allowed positions.
    let q = Tensor::new(
      vec![
        1.0, 0.0, //
        1.0, 0.0, //
        1.0, 0.0,
      ],
      vec![3, 2],
    );
    let k = q.clone();
    let v = Tensor::new(
      vec![
        1.0, 0.0, //
        0.0, 1.0, //
        0.0, 0.0,
      ],
      vec![3, 2],
    );

    let (_output, cache) = attention(&q, &k, &v);

    // Cache should hold the post-softmax attention weights.
    assert_eq!(cache.weights.shape(), &[3, 3]);
    let w = cache.weights.data();
    // Row 0: token 0 only sees itself.
    assert!((w[0] - 1.0).abs() < 1e-3, "w[0,0] = {}", w[0]);
    assert!((w[1] - 0.0).abs() < 1e-3, "w[0,1] = {}", w[1]);
    assert!((w[2] - 0.0).abs() < 1e-3, "w[0,2] = {}", w[2]);
    // Row 1: uniform over positions 0, 1.
    assert!((w[3] - 0.5).abs() < 1e-3, "w[1,0] = {}", w[3]);
    assert!((w[4] - 0.5).abs() < 1e-3, "w[1,1] = {}", w[4]);
    assert!((w[5] - 0.0).abs() < 1e-3, "w[1,2] = {}", w[5]);
    // Row 2: uniform over all 3.
    assert!((w[6] - 0.333).abs() < 1e-2, "w[2,0] = {}", w[6]);
    assert!((w[7] - 0.333).abs() < 1e-2, "w[2,1] = {}", w[7]);
    assert!((w[8] - 0.333).abs() < 1e-2, "w[2,2] = {}", w[8]);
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

    let (output, _cache) = attention(&q, &k, &v);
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

    let (output, _cache) = mha.forward(&input);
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

  /// QK-LayerNorm: with deliberately huge `w_q` / `w_k` magnitudes, an
  /// MHA *without* QK-LN saturates softmax (entropy → 0). With QK-LN
  /// active inside each head, Q and K rows are unit-variance, so
  /// `Q·K^T / √d_k` magnitudes are bounded by ~`√d_k` no matter how big
  /// the projection weights get — softmax stays well-distributed and
  /// attention entropy holds well above zero.
  ///
  /// This is the v3.3 target: kill the attention-entropy-collapse failure
  /// mode that v3.1 and v3.2 both hit. The threshold here is intentionally
  /// loose — exact entropy depends on causal-mask geometry at this seq_len.
  ///
  /// What this test forces you to land:
  ///   1. Two `Vec<LayerNorm>` fields on `MultiHeadAttention` (Q-path,
  ///      K-path), `num_heads` long each, dim `d_k`.
  ///   2. Init them in `MultiHeadAttention::new` (γ=1, β=0 via
  ///      `LayerNorm::new`).
  ///   3. Inside the per-head loop in `forward`, call each LN's `forward`
  ///      on the sliced `h_q`/`h_k` before passing to `attention(...)`.
  ///      The LN caches can be discarded with `_` for this forward-only
  ///      test; the backward pass + `MultiHeadAttentionCache` plumbing
  ///      comes in the next increment.
  ///
  /// Math sketch (why this MUST be red before QK-LN, green after):
  ///   - `w_q` / `w_k` filled with ±30 → unnormed Q rows have entries
  ///     O(30 · ||input row|| · √d_model) ≈ O(60).
  ///   - Scores per element ≈ O(60²/√d_k) ≈ O(2500).
  ///   - softmax(2500) is ~one-hot → row entropy ≈ 0 across all queries.
  ///   - Post-QK-LN: each row of Q has unit variance, so |h_q[i]| ≤ √d_k.
  ///     Scores ≤ d_k/√d_k = √d_k ≈ 1.4 per element.
  ///   - softmax of O(1) logits is well-distributed → row entropy near
  ///     `ln(allowed_keys)` for each row.
  ///   - Max possible mean entropy at seq_len=4 under causal mask =
  ///     (0 + ln2 + ln3 + ln4)/4 ≈ 0.79. Threshold 0.3 leaves wide margin.
  #[test]
  fn qk_layernorm_prevents_attention_entropy_collapse() {
    let mut mha = MultiHeadAttention::new(4, 2);
    let big = 30.0_f32;
    let w_qk = Tensor::new(
      vec![
        big, -big, big, -big, //
        -big, big, -big, big, //
        big, big, -big, -big, //
        -big, -big, big, big,
      ],
      vec![4, 4],
    );
    mha.w_q = w_qk.clone();
    mha.w_k = w_qk.clone();
    // V and O don't matter for the entropy assertion (entropy is read off
    // the softmax weights, before they multiply V). Keep them small/sane.
    mha.w_v = Tensor::new(vec![0.1; 16], vec![4, 4]);
    mha.w_o = Tensor::new(vec![0.1; 16], vec![4, 4]);

    // 4 tokens, d_model=4, all rows distinct so Q and K rows aren't
    // accidentally identical (which would give uniform attention for
    // a degenerate reason that has nothing to do with QK-LN).
    let input = Tensor::new(
      vec![
        1.0, 0.5, -0.3, 0.2, //
        0.4, -0.6, 0.8, 0.1, //
        -0.7, 0.3, 0.5, -0.4, //
        0.6, 0.2, -0.5, 0.7,
      ],
      vec![4, 4],
    );

    let (_out, cache) = mha.forward(&input);
    let entropy = cache.mean_entropy();

    assert!(
      entropy > 0.3,
      "QK-LN should hold mean attention entropy well above 0 in the face \
       of huge w_q/w_k. Got {entropy}. Without QK-LN this saturates to ~0 \
       (one-hot softmax); with QK-LN it should be ≈ 0.5–0.8."
    );
  }
}

// jares's notes
// softmax "picks the winner", but not 100%
// it amplifies differences
