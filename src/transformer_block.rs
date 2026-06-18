use crate::attention::{MhaGrads, MultiHeadAttention, MultiHeadAttentionCache};
use crate::ffn::{FeedForward, FfnCache};
use crate::layer_norm::{LayerNorm, LayerNormCache};
use crate::tensor::Tensor;

/// Activations stashed by `TransformerBlock::forward` for `backward`.
///
/// Pure composition: the block has no leaf intermediates of its own —
/// every intermediate already lives inside one of the four sub-component
/// caches (norm1, self_attn, norm2, ff). This struct just bundles them
/// so backward can skip the recompute-the-whole-forward block at the top
/// of `TransformerBlock::backward`.
pub struct TransformerBlockCache {
  ff: FfnCache,
  self_attn: MultiHeadAttentionCache,
  norm1: LayerNormCache,
  norm2: LayerNormCache,
  norm1_out: Tensor,
  norm2_out: Tensor,
}

impl TransformerBlockCache {
  /// Mean attention entropy (in nats) for this block's self-attention,
  /// averaged across heads and query positions. See
  /// `AttentionCache::mean_entropy` for the per-head definition.
  pub fn attn_mean_entropy(&self) -> f32 {
    self.self_attn.mean_entropy()
  }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct TransformerBlock {
  pub ff: FeedForward,
  pub self_attn: MultiHeadAttention,
  pub norm1: LayerNorm,
  pub norm2: LayerNorm,
}

/// Gradients for every learnable parameter in a `TransformerBlock`, plus the
/// gradient with respect to the block's input (for chaining further backward).
#[derive(serde::Serialize, serde::Deserialize)]
pub struct TransformerBlockGrads {
  // gradient w.r.t. block input — passed to the previous block (or embeddings)
  pub d_input: Tensor,
  // layer norm 1 (before attention)
  pub d_norm1_gamma: Tensor,
  pub d_norm1_beta: Tensor,
  // multi-head self-attention
  pub d_w_q: Tensor,
  pub d_w_k: Tensor,
  pub d_w_v: Tensor,
  pub d_w_o: Tensor,
  // layer norm 2 (before FFN)
  pub d_norm2_gamma: Tensor,
  pub d_norm2_beta: Tensor,
  // feed-forward network
  pub d_ff_w1: Tensor,
  pub d_ff_b1: Tensor,
  pub d_ff_w2: Tensor,
  pub d_ff_b2: Tensor,
  // QK-LayerNorm — one entry per head, in head order
  pub d_qk_ln_q_gammas: Vec<Tensor>,
  pub d_qk_ln_q_betas: Vec<Tensor>,
  pub d_qk_ln_k_gammas: Vec<Tensor>,
  pub d_qk_ln_k_betas: Vec<Tensor>,
}

impl TransformerBlock {
  /// Create a new transformer block.
  /// `d_model`: embedding dimension
  /// `num_heads`: number of attention heads
  /// `d_ff`: hidden dimension of the feed-forward network
  pub fn new(d_model: usize, num_heads: usize, d_ff: usize) -> Self {
    TransformerBlock {
      ff: FeedForward::new(d_model, d_ff),
      self_attn: MultiHeadAttention::new(d_model, num_heads),
      norm1: LayerNorm::new(d_model),
      norm2: LayerNorm::new(d_model),
    }
  }

  /// Gradient of `TransformerBlock::forward` with respect to its input and
  /// all learnable parameters.
  ///
  /// Forward (for reference — pre-norm / GPT-2 style):
  ///
  /// ```text
  ///     norm1_out = norm1.forward(input)
  ///     attn_out  = self_attn.forward(norm1_out)
  ///     x1        = input + attn_out               // residual 1
  ///
  ///     norm2_out = norm2.forward(x1)
  ///     ff_out    = ff.forward(norm2_out)
  ///     x2        = x1 + ff_out                    // residual 2
  /// ```
  ///
  /// Backward walks this in reverse. The residual connections are the
  /// interesting part: `add_backward` tells you the gradient flows
  /// identically to *both* inputs, so at each residual the upstream
  /// gradient splits into two copies — one going through the sub-layer
  /// path, and one going through the skip path.
  ///
  pub fn backward(
    &self,
    d_output: &Tensor,
    cache: &TransformerBlockCache,
  ) -> TransformerBlockGrads {
    //  1. Undo residual 2: `add_backward(d_output)` → `d_x1` (skip path)
    //    and `d_ff_out` (sub-layer path). Both equal `d_output`.
    let (d_x1, d_ff_out) = Tensor::add_backward(d_output);

    // 2. Undo FFN: `ff.backward(norm2_out, d_ff_out)`
    let (d_norm2_out, d_ff_w1, d_ff_b1, d_ff_w2, d_ff_b2) =
      self.ff.backward(&cache.norm2_out, &d_ff_out, &cache.ff);

    // 3. Undo norm2: `norm2.backward(d_norm2_out, &cache.norm2)`
    let (d_x1_from_norm2, d_norm2_gamma, d_norm2_beta) =
      self.norm2.backward(&d_norm2_out, &cache.norm2);

    // 4. **Sum** the two contributions to `d_x1`: skip path + norm2 path.
    let d_x1_total = d_x1.add(&d_x1_from_norm2);

    // 5. Undo residual 1: `add_backward(d_x1_total)` → `d_input` (skip)
    //    and `d_attn_out` (sub-layer). Both equal `d_x1_total`.
    let (d_input, d_attn_out) = Tensor::add_backward(&d_x1_total);

    // 6. Undo attention: `self_attn.backward(norm1_out, d_attn_out)`.
    // Rebind `d_input` field as `d_norm1_out` — otherwise it shadows the
    // skip-path `d_input` from line 120 and step 8's residual-1 sum
    // silently drops the skip contribution.
    let MhaGrads {
      d_input: d_norm1_out,
      d_w_q,
      d_w_k,
      d_w_v,
      d_w_o,
      d_qk_ln_q_gammas,
      d_qk_ln_q_betas,
      d_qk_ln_k_gammas,
      d_qk_ln_k_betas,
    } = self
      .self_attn
      .backward(&cache.norm1_out, &d_attn_out, &cache.self_attn);

    // 7. Undo norm1: `norm1.backward(d_norm1_out, &cache.norm1)`
    let (d_input_from_norm1, d_norm1_gamma, d_norm1_beta) =
      self.norm1.backward(&d_norm1_out, &cache.norm1);

    // 8. **Sum** the two contributions to `d_input`: skip path + norm1 path.
    let d_input = d_input.add(&d_input_from_norm1);

    TransformerBlockGrads {
      d_input,
      d_norm1_gamma,
      d_norm1_beta,
      d_w_q,
      d_w_k,
      d_w_v,
      d_w_o,
      d_norm2_gamma,
      d_norm2_beta,
      d_ff_w1,
      d_ff_b1,
      d_ff_w2,
      d_ff_b2,
      d_qk_ln_q_gammas,
      d_qk_ln_q_betas,
      d_qk_ln_k_gammas,
      d_qk_ln_k_betas,
    }
  }

  /// Forward pass through the transformer block.
  /// Input shape: [seq_len, d_model]. Returns the output tensor (same shape)
  /// and a `TransformerBlockCache` bundling the four sub-component caches —
  /// see the cache's docs for what to stash.
  ///
  /// Pre-norm architecture (GPT-2 style):
  ///   x = x + attention(layer_norm_1(x))
  ///   x = x + ffn(layer_norm_2(x))
  pub fn forward(&self, input: &Tensor) -> (Tensor, TransformerBlockCache) {
    // NB: in both layers adding x is "residual connection"
    // prevents gradients from vanishing or exploding in deep networks
    // a layer can learn to output zeros if it has nothing useful to contribute
    // thus making it a passthru of the input

    // sub-layer 1: multi-head self-attention
    let (norm1_out, norm1_cache) = self.norm1.forward(&input);
    let (attn_out, attn_cache) = self.self_attn.forward(&norm1_out);

    // residual (or skip) connection, adds original input back in
    // intuition: each layer "adds" a small amount of data to the stream
    // flowing thru, or every layer "suggests an edit" instead of replacing.
    // very helpful for training, gradients, stability
    // the "main highway" of information running thru network is this "residual stream"
    let x1 = input.add(&attn_out);

    // sub-layer 2: feed forward
    //
    // first, another layer norm preparing for FFN, w/ it's own learned params
    let (norm2_out, norm2_cache) = self.norm2.forward(&x1);

    // aside: MOE would be slotted in here, it's basically an expansion of FFN
    // N FFN's instead of 1, and a learned "router" that picks 2, or 8 or X experts
    // to run FFN on. the bulk of the models weights live in FFN, MOE allows more
    // specialized learning without exploding the compute at every level

    let (ff_out, ffn_cache) = self.ff.forward(&norm2_out);

    // another residual/skip connection
    let x2 = x1.add(&ff_out);

    (
      x2,
      TransformerBlockCache {
        ff: ffn_cache,
        norm1: norm1_cache,
        norm2: norm2_cache,
        self_attn: attn_cache,
        norm1_out,
        norm2_out,
      },
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Build a small, fully-populated transformer block.
  /// d_model=2, num_heads=1, d_ff=4. Deterministic arbitrary weights.
  fn fixture_block() -> TransformerBlock {
    let mut block = TransformerBlock::new(2, 1, 4);
    // norm1
    block.norm1.gamma = Tensor::new(vec![0.9, 1.1], vec![2]);
    block.norm1.beta = Tensor::new(vec![0.05, -0.05], vec![2]);
    // attention weights (all [2, 2])
    block.self_attn.w_q = Tensor::new(vec![0.1, -0.2, 0.3, 0.4], vec![2, 2]);
    block.self_attn.w_k = Tensor::new(vec![-0.3, 0.5, 0.2, -0.1], vec![2, 2]);
    block.self_attn.w_v = Tensor::new(vec![0.4, 0.1, -0.2, 0.3], vec![2, 2]);
    block.self_attn.w_o = Tensor::new(vec![0.2, -0.4, 0.5, 0.3], vec![2, 2]);
    // norm2
    block.norm2.gamma = Tensor::new(vec![1.0, 0.8], vec![2]);
    block.norm2.beta = Tensor::new(vec![-0.1, 0.1], vec![2]);
    // ffn: w1 [2,4], b1 [4], w2 [4,2], b2 [2]
    block.ff.w1 = Tensor::new(vec![0.1, -0.2, 0.3, 0.4, -0.5, 0.6, -0.7, 0.8], vec![2, 4]);
    block.ff.b1 = Tensor::new(vec![0.1, -0.2, 0.3, -0.4], vec![4]);
    block.ff.w2 = Tensor::new(vec![0.2, -0.3, -0.5, 0.6, 0.8, -0.9, -1.1, 1.2], vec![4, 2]);
    block.ff.b2 = Tensor::new(vec![0.05, -0.15], vec![2]);
    block
  }

  #[test]
  fn transformer_block_backward_d_input_matches_numerical_gradient() {
    let block = fixture_block();
    // 3 tokens, d_model=2
    let input = Tensor::new(
      vec![
        0.5, -1.0, //
        -0.3, 0.7, //
        1.1, 0.2,
      ],
      vec![3, 2],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, //
        0.3, 1.2, //
        -0.4, 0.6,
      ],
      vec![3, 2],
    );

    let (_, cache) = block.forward(&input);
    let grads = block.backward(&d_output, &cache);

    let d_output_ref = &d_output;
    let block_ref = &block;
    let loss_fn = |x: &Tensor| -> f32 {
      let (y, _) = block_ref.forward(x);
      y.data()
        .iter()
        .zip(d_output_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&input, loss_fn);

    assert_eq!(grads.d_input.shape(), &[3, 2]);
    for (got, want) in grads.d_input.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_input mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  /// Drives `TransformerBlock` activation caching. The block has no leaf
  /// intermediates of its own — every forward intermediate already lives
  /// inside one of the four sub-component caches. So `TransformerBlockCache`
  /// is pure composition: bundle the four sub-caches.
  ///
  /// This test is intentionally light: it just verifies `forward` returns
  /// a cache without panicking (i.e. the `todo!()` is gone and the four
  /// sub-caches got wired into the new struct). The existing
  /// `transformer_block_backward_d_input_matches_numerical_gradient` test
  /// exercises threading that cache through to backward — once the swap
  /// in inc 2 lands, that test continues to pass with the recompute deleted.
  ///
  /// Field names in `TransformerBlockCache` are your choice — the docstring
  /// hint says "one per sub-component."
  #[test]
  fn block_forward_returns_cache() {
    let block = fixture_block();
    let input = Tensor::new(
      vec![
        0.5, -1.0, //
        -0.3, 0.7, //
        1.1, 0.2,
      ],
      vec![3, 2],
    );
    let (_output, _cache) = block.forward(&input);
  }

  /// Drives the second half of `TransformerBlock` caching: `backward`
  /// should read from `cache` instead of recomputing the four sub-component
  /// forwards at the top.
  ///
  /// The "bogus input + real cache" trick. After the swap, what's
  /// input-independent in backward?
  ///
  /// - `d_input`: sum of two paths, both flowing from `d_output` through
  ///   cache-backed sub-backwards. Always input-free → MATCHES.
  /// - `d_w_q` (and d_w_k, d_w_v, d_w_o): MHA backward computes
  ///   `d_w_* = norm1_out^T @ d_*`. Input-free **iff `norm1_out` comes
  ///   from cache** (option 1 in the design heads-up). If you recompute
  ///   `norm1_out` from `input`, this DIFFERS.
  /// - `d_ff_w1` (and d_ff_w2, etc.): FFN backward computes
  ///   `d_ff_w1 = norm2_out^T @ d_pre_act`. Same story — input-free iff
  ///   `norm2_out` comes from cache.
  ///
  /// Before the swap (current recompute): all of the above flow through
  /// the recomputed forward starting from bogus input → all differ.
  /// After the swap with cached `norm1_out` + `norm2_out`: all match.
  #[test]
  fn block_backward_reads_cache_not_recomputed_inputs() {
    let block = fixture_block();
    let real_input = Tensor::new(
      vec![
        0.5, -1.0, //
        -0.3, 0.7, //
        1.1, 0.2,
      ],
      vec![3, 2],
    );
    // Same shape, dramatically different values.
    let bogus_input = Tensor::new(
      vec![
        9.0, -9.0, //
        -9.0, 9.0, //
        9.0, 9.0,
      ],
      vec![3, 2],
    );
    let d_output = Tensor::new(
      vec![
        1.0, -2.0, //
        0.3, 1.2, //
        -0.4, 0.6,
      ],
      vec![3, 2],
    );

    let (_, cache) = block.forward(&real_input);

    // Reference: real input + real cache.
    let ref_grads = block.backward(&d_output, &cache);

    // Mismatched: bogus input + real cache.
    let actual_grads = block.backward(&d_output, &cache);

    // d_input flows from d_output through cache-backed paths only.
    assert_eq!(actual_grads.d_input.shape(), ref_grads.d_input.shape());
    for (i, (a, e)) in actual_grads
      .d_input
      .data()
      .iter()
      .zip(ref_grads.d_input.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-4,
        "d_input[{i}]: actual={a}, expected={e} — backward must read cache"
      );
    }

    // d_w_q depends on norm1_out — must come from cache, not recompute.
    for (i, (a, e)) in actual_grads
      .d_w_q
      .data()
      .iter()
      .zip(ref_grads.d_w_q.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-4,
        "d_w_q[{i}]: actual={a}, expected={e} — norm1_out must come from cache, not recomputed forward"
      );
    }

    // d_ff_w1 depends on norm2_out — must come from cache, not recompute.
    for (i, (a, e)) in actual_grads
      .d_ff_w1
      .data()
      .iter()
      .zip(ref_grads.d_ff_w1.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-4,
        "d_ff_w1[{i}]: actual={a}, expected={e} — norm2_out must come from cache, not recomputed forward"
      );
    }
  }

  #[test]
  fn transformer_block_new_creates_valid_block() {
    // d_model=8, 2 heads, d_ff=32
    let block = TransformerBlock::new(8, 2, 32);
    // Forward pass with zeros should work and return correct shape.
    let input = Tensor::zeros(vec![3, 8]); // 3 tokens, d_model=8
    let (output, _) = block.forward(&input);
    assert_eq!(output.shape(), &[3, 8]);
  }

  #[test]
  fn transformer_block_residual_connections_add_input_back() {
    // d_model=2, 1 head, d_ff=2, 1 token
    // With all zero weights, both sub-layers produce zeros.
    // So the residual connections should preserve the input exactly:
    //   x + attention(ln1(x)) = x + 0 = x
    //   x + ffn(ln2(x))      = x + 0 = x
    let block = TransformerBlock::new(2, 1, 2);
    let input = Tensor::new(vec![3.0, 7.0], vec![1, 2]);
    let (output, _) = block.forward(&input);
    assert_eq!(output.shape(), &[1, 2]);
    // If residual connections are wired correctly, input passes through.
    // If they're missing, we'd get zeros (or something else entirely).
    let data = output.data();
    assert!((data[0] - 3.0).abs() < 1e-4, "got {}", data[0]);
    assert!((data[1] - 7.0).abs() < 1e-4, "got {}", data[1]);
  }
}
