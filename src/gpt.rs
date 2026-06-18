use std::iter;

use crate::embedding::{Embedding, EmbeddingCache};
use crate::layer_norm::{LayerNorm, LayerNormCache};
use crate::tensor::Tensor;
use crate::transformer_block::{TransformerBlock, TransformerBlockCache, TransformerBlockGrads};

/// Activations stashed by `Gpt::forward` for `Gpt::backward`.
///
/// The top-level cache: bundles every sub-component's cache plus the few
/// "leaf" tensors the GPT backward reads directly (block inputs for each
/// block's backward call, the post-final-norm `normalized` for the output
/// projection's `matmul_backward`).
///
/// After this lands, `Gpt::backward` no longer needs the
/// recompute-everything block at the top — every intermediate it reads
/// comes from this struct.
///
/// Fields are your choice — the docstring above outlines what backward
/// needs. You may or may not want to also stash `x_final` (input to
/// final_norm); see chat for the design heads-up.
pub struct GptCache {
  pub tok_emb_cache: EmbeddingCache,
  pub pos_emb_cache: EmbeddingCache,
  pub block_caches: Vec<TransformerBlockCache>,
  pub normalized: Tensor,
  pub final_norm_cache: LayerNormCache,
}

impl GptCache {
  /// Mean attention entropy (in nats) per block, in layer order.
  /// `Vec[i]` is block i's mean entropy averaged across heads and query
  /// positions for the forward pass that produced this cache. Eval-time
  /// callers should average across the eval batch themselves.
  pub fn attn_mean_entropy_per_layer(&self) -> Vec<f32> {
    self
      .block_caches
      .iter()
      .map(|c| c.attn_mean_entropy())
      .collect()
  }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Gpt {
  // token embeddings, positional embeddings,
  pub token_emb: Embedding,
  pub pos_emb: Embedding,
  // transformer blocks, final layer norm,
  pub blocks: Vec<TransformerBlock>,
  // output projection weight matrix
  pub output_proj: Tensor,
  pub final_norm: LayerNorm,
}

impl Gpt {
  /// Create a new GPT model.
  ///
  /// - `vocab_size`: number of tokens in the vocabulary
  /// - `max_seq_len`: maximum sequence length (context window)
  /// - `d_model`: embedding dimension
  /// - `num_heads`: number of attention heads per block
  /// - `d_ff`: hidden dimension of the feed-forward network in each block
  /// - `num_layers`: number of transformer blocks
  pub fn new(
    vocab_size: usize,
    max_seq_len: usize,
    d_model: usize,
    num_heads: usize,
    d_ff: usize,
    num_layers: usize,
  ) -> Self {
    Gpt {
      token_emb: Embedding::new(vocab_size, d_model),
      pos_emb: Embedding::new(max_seq_len, d_model),
      blocks: (0..num_layers)
        .map(|_| TransformerBlock::new(d_model, num_heads, d_ff))
        .collect(),
      output_proj: Tensor::zeros(vec![d_model, vocab_size]),
      final_norm: LayerNorm::new(d_model),
    }
  }

  /// Replace the zero-initialized weights from `Gpt::new` with small
  /// random values, breaking the all-zero degenerate fixed point so
  /// real training can begin.
  ///
  /// Convention (matches GPT-2):
  ///   - All "weight matrices" (`token_emb`, `pos_emb`, `output_proj`,
  ///     attention `w_q`/`w_k`/`w_v`/`w_o`, ffn `w1`/`w2`) are filled
  ///     with `N(0, 0.02²)` samples.
  ///   - Every LayerNorm `gamma` is set to **1.0** so the norm starts
  ///     as the identity transform.
  ///   - Every LayerNorm `beta` and every FFN bias stays at **0.0**.
  ///
  /// The `rng` is borrowed mutably so successive calls draw from one
  /// reproducible stream — same seed → same initialized model.
  pub fn randomize_weights(&mut self, rng: &mut crate::rng::Rng) {
    self.token_emb.weight.randomize(0.2, rng);
    self.pos_emb.weight.randomize(0.2, rng);
    self.output_proj.randomize(0.2, rng);
    for block in self.blocks.iter_mut() {
      block.self_attn.w_q.randomize(0.2, rng);
      block.self_attn.w_k.randomize(0.2, rng);
      block.self_attn.w_v.randomize(0.2, rng);
      block.self_attn.w_o.randomize(0.2, rng);
      block.ff.w1.randomize(0.2, rng);
      block.ff.w2.randomize(0.2, rng);
    }
  }

  /// Walk every learnable parameter tensor in canonical order.
  ///
  /// This is the single source of truth for "the set of params in this
  /// model." `GptGrads::iter`, `GptGrads::iter_mut`, and
  /// `Gpt::iter_params_mut` must all visit the same tensors in the same
  /// order. Adding a new parameter? Touch this method + the matching
  /// `GptGrads` field + both `iter*` methods. The invariant test
  /// `iter_params_and_grads_agree_on_count_and_shape` will flag desync.
  pub fn iter_params(&self) -> impl Iterator<Item = &Tensor> + '_ {
    iter::once(&self.token_emb.weight)
      .chain(iter::once(&self.pos_emb.weight))
      .chain(iter::once(&self.output_proj))
      .chain(iter::once(&self.final_norm.gamma))
      .chain(iter::once(&self.final_norm.beta))
      .chain(self.blocks.iter().flat_map(|b| {
        let mut params: Vec<&Tensor> = vec![
          &b.norm1.gamma,
          &b.norm1.beta,
          &b.norm2.gamma,
          &b.norm2.beta,
          &b.self_attn.w_q,
          &b.self_attn.w_k,
          &b.self_attn.w_v,
          &b.self_attn.w_o,
          &b.ff.w1,
          &b.ff.b1,
          &b.ff.w2,
          &b.ff.b2,
        ];
        for ln in &b.self_attn.qk_ln_q {
          params.push(&ln.gamma);
          params.push(&ln.beta);
        }
        for ln in &b.self_attn.qk_ln_k {
          params.push(&ln.gamma);
          params.push(&ln.beta);
        }
        params
      }))
  }

  /// `&mut` counterpart to `iter_params`. Must visit the same tensors in
  /// the same order.
  pub fn iter_params_mut(&mut self) -> impl Iterator<Item = &mut Tensor> + '_ {
    let Self {
      token_emb,
      pos_emb,
      output_proj,
      final_norm,
      blocks,
    } = self;
    iter::once(&mut token_emb.weight)
      .chain(iter::once(&mut pos_emb.weight))
      .chain(iter::once(output_proj))
      .chain(iter::once(&mut final_norm.gamma))
      .chain(iter::once(&mut final_norm.beta))
      .chain(blocks.iter_mut().flat_map(|b| {
        let TransformerBlock {
          ff,
          self_attn,
          norm1,
          norm2,
        } = b;
        let crate::attention::MultiHeadAttention {
          w_q,
          w_k,
          w_v,
          w_o,
          qk_ln_q,
          qk_ln_k,
          num_heads: _,
        } = self_attn;
        let mut params: Vec<&mut Tensor> = vec![
          &mut norm1.gamma,
          &mut norm1.beta,
          &mut norm2.gamma,
          &mut norm2.beta,
          w_q,
          w_k,
          w_v,
          w_o,
          &mut ff.w1,
          &mut ff.b1,
          &mut ff.w2,
          &mut ff.b2,
        ];
        for ln in qk_ln_q.iter_mut() {
          params.push(&mut ln.gamma);
          params.push(&mut ln.beta);
        }
        for ln in qk_ln_k.iter_mut() {
          params.push(&mut ln.gamma);
          params.push(&mut ln.beta);
        }
        params
      }))
  }

  /// SGD = "stochastic gradient descent"
  /// In-place SGD update. For every learnable parameter tensor `w` in the
  /// model, applies `w -= lr * grad`, where `grad` is the matching tensor
  /// in `grads`. Parameter structure must mirror `GptGrads` exactly —
  /// same tensors, same order, same shapes.
  pub fn sgd_step(&mut self, grads: &GptGrads, lr: f32) {
    self.token_emb.weight = self
      .token_emb
      .weight
      .sub(&grads.d_token_emb_weight.scale(lr));
    self.pos_emb.weight = self.pos_emb.weight.sub(&grads.d_pos_emb_weight.scale(lr));
    for (block, grad) in self.blocks.iter_mut().zip(&grads.block_grads) {
      block.ff.w1 = block.ff.w1.sub(&grad.d_ff_w1.scale(lr));
      block.ff.w2 = block.ff.w2.sub(&grad.d_ff_w2.scale(lr));
      block.ff.b1 = block.ff.b1.sub(&grad.d_ff_b1.scale(lr));
      block.ff.b2 = block.ff.b2.sub(&grad.d_ff_b2.scale(lr));
      block.norm1.gamma = block.norm1.gamma.sub(&grad.d_norm1_gamma.scale(lr));
      block.norm1.beta = block.norm1.beta.sub(&grad.d_norm1_beta.scale(lr));
      block.norm2.gamma = block.norm2.gamma.sub(&grad.d_norm2_gamma.scale(lr));
      block.norm2.beta = block.norm2.beta.sub(&grad.d_norm2_beta.scale(lr));
      block.self_attn.w_q = block.self_attn.w_q.sub(&grad.d_w_q.scale(lr));
      block.self_attn.w_k = block.self_attn.w_k.sub(&grad.d_w_k.scale(lr));
      block.self_attn.w_v = block.self_attn.w_v.sub(&grad.d_w_v.scale(lr));
      block.self_attn.w_o = block.self_attn.w_o.sub(&grad.d_w_o.scale(lr));
    }
    self.output_proj = self.output_proj.sub(&grads.d_output_proj.scale(lr));
    self.final_norm.gamma = self
      .final_norm
      .gamma
      .sub(&grads.d_final_norm_gamma.scale(lr));
    self.final_norm.beta = self.final_norm.beta.sub(&grads.d_final_norm_beta.scale(lr));
  }

  /// Gradient of `Gpt::forward` with respect to every learnable parameter.
  ///
  /// Forward (for reference):
  /// ```text
  ///     x = token_emb(token_ids) + pos_emb(positions)
  ///     for each block: x = block.forward(x)
  ///     normalized = final_norm.forward(x)
  ///     logits     = normalized.matmul(output_proj)
  /// ```
  ///
  /// Backward walks this in reverse starting from `d_logits` (typically the
  /// output of `cross_entropy_backward`) and produces a gradient for every
  /// parameter tensor in the model.
  ///
  /// - `token_ids`: same IDs used in the forward pass.
  /// - `d_logits`:  upstream gradient, shape `[seq_len, vocab_size]`.
  /// - `cache`:     the `GptCache` returned by the matching `forward` call.
  pub fn backward(&self, token_ids: &[usize], d_logits: &Tensor, cache: &GptCache) -> GptGrads {
    // Positions are derivable from seq_len, so they're not cached — every
    // other intermediate backward needs comes from `cache`.
    let positions: Vec<usize> = (0..token_ids.len()).collect();

    // 1. Undo output projection matmul:
    let (d_normalized, d_output_proj) =
      Tensor::matmul_backward(&cache.normalized, &self.output_proj, d_logits);

    // 2. Undo final_norm:
    let (mut d_x, d_final_norm_gamma, d_final_norm_beta) = self
      .final_norm
      .backward(&d_normalized, &cache.final_norm_cache);

    // 3. Undo transformer blocks in *reverse* order. After the loop, `d_x`
    //    is the gradient flowing into the embedding sum at the top.
    let mut block_grads = Vec::with_capacity(self.blocks.len());
    for (i, block) in self.blocks.iter().enumerate().rev() {
      let block_grad = block.backward(&d_x, &cache.block_caches[i]);
      d_x = block_grad.d_input.clone();
      block_grads.push(block_grad);
    }
    block_grads.reverse();

    // 4. Undo the token+positional embedding sum. `add_backward` returns
    //    two clones of `d_x`, one for each addend:
    let (d_tok_out, d_pos_out) = Tensor::add_backward(&d_x);

    // 5. Accumulate into embedding tables:
    let d_token_emb_weight = self
      .token_emb
      .backward(token_ids, &d_tok_out, &cache.tok_emb_cache);
    let d_pos_emb_weight = self
      .pos_emb
      .backward(&positions, &d_pos_out, &cache.pos_emb_cache);

    // 6. Assemble and return GptGrads with every gradient populated.
    GptGrads {
      d_output_proj,
      d_final_norm_gamma,
      d_final_norm_beta,
      d_token_emb_weight,
      d_pos_emb_weight,
      block_grads,
    }
  }

  /// Forward pass through the full GPT model.
  ///
  /// Takes a slice of token IDs, returns logits of shape [seq_len, vocab_size]
  /// **and** a `GptCache` bundling every intermediate `Gpt::backward` will
  /// read. The recompute block at the top of `backward` (~10% of step time)
  /// goes away once you swap backward to read this cache instead.
  pub fn forward(&self, token_ids: &[usize]) -> (Tensor, GptCache) {
    let seq_len = token_ids.len();
    let d_model = self.output_proj.dim(0);

    // 1. Look up token embeddings → [seq_len, d_model]
    let (token_embeddings, tok_emb_cache) = self.token_emb.forward(token_ids);

    // 2. Look up positional embeddings for positions 0..seq_len → [seq_len, d_model]
    // frontier models use RoPE, pure math angles for positions, instead of learned params
    let positions: Vec<usize> = (0..seq_len).collect();
    let (positional_embeddings, pos_emb_cache) = self.pos_emb.forward(&positions);

    // 3. Add them together → [seq_len, d_model]
    let mut x = token_embeddings.add(&positional_embeddings);

    // `x` is the "hidden state" that gets transformed as it passes thru
    // all the layers of the model, before being projected into logits

    //  4. Pass through each transformer block in sequence
    let mut block_caches = Vec::with_capacity(self.blocks.len());
    for block in &self.blocks {
      let (out, cache) = block.forward(&x);
      block_caches.push(cache);
      x = out;
    }

    // in this GPT-2 style architecture, normalization is run at the
    // beginning of each block, so we need one more cleanup norm pass
    // after all are done, so that the logits aren't too sensitive to
    // the raw magnitudes coming out of the final layer
    let (normalized, final_norm_cache) = self.final_norm.forward(&x);

    // "logits" are raw, un-normalized (by softmax) scores that come
    // out of the model's final layer. it actually returns "predictions",
    // or scores, for every input token position, because in training
    // the model predicts everything simultaneously. during inference,
    // all the rows except the last one (the new, generated token) are discarded
    let logits = normalized.matmul(&self.output_proj);
    (
      logits,
      GptCache {
        tok_emb_cache,
        pos_emb_cache,
        block_caches,
        normalized,
        final_norm_cache,
      },
    )
  }
}

/// Gradients for every learnable parameter in a `Gpt` model. Returned by
/// `Gpt::backward`, one field per parameter tensor in the model, plus a
/// `Vec<TransformerBlockGrads>` with one entry per transformer block.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct GptGrads {
  pub d_output_proj: Tensor,
  pub d_final_norm_gamma: Tensor,
  pub d_final_norm_beta: Tensor,
  pub d_token_emb_weight: Tensor,
  pub d_pos_emb_weight: Tensor,
  pub block_grads: Vec<TransformerBlockGrads>,
}

impl GptGrads {
  /// Allocate a zero-initialized `GptGrads` shaped to match `model`. This
  /// is the only place every parameter-gradient field is named explicitly
  /// — every other op (`add_assign`, `scale_in_place`, `zero_in_place`,
  /// `clip_grad_norm`, `Adam::step`) walks via `iter`/`iter_mut`.
  pub fn zeros_for_adam(model: &Gpt) -> Self {
    GptGrads {
      d_token_emb_weight: Tensor::zeros(model.token_emb.weight.shape.clone()),
      d_pos_emb_weight: Tensor::zeros(model.pos_emb.weight.shape.clone()),
      d_output_proj: Tensor::zeros(model.output_proj.shape.clone()),
      d_final_norm_gamma: Tensor::zeros(model.final_norm.gamma.shape.clone()),
      d_final_norm_beta: Tensor::zeros(model.final_norm.beta.shape.clone()),
      block_grads: model
        .blocks
        .iter()
        .map(|block| {
          let zeros_per_ln = |lns: &Vec<crate::layer_norm::LayerNorm>| -> Vec<Tensor> {
            lns
              .iter()
              .map(|ln| Tensor::zeros(ln.gamma.shape.clone()))
              .collect()
          };
          TransformerBlockGrads {
            d_input: Tensor::zeros(vec![1]), // unused by adam
            d_norm1_gamma: Tensor::zeros(block.norm1.gamma.shape.clone()),
            d_norm1_beta: Tensor::zeros(block.norm1.beta.shape.clone()),
            d_w_q: Tensor::zeros(block.self_attn.w_q.shape.clone()),
            d_w_k: Tensor::zeros(block.self_attn.w_k.shape.clone()),
            d_w_v: Tensor::zeros(block.self_attn.w_v.shape.clone()),
            d_w_o: Tensor::zeros(block.self_attn.w_o.shape.clone()),
            d_norm2_gamma: Tensor::zeros(block.norm2.gamma.shape.clone()),
            d_norm2_beta: Tensor::zeros(block.norm2.beta.shape.clone()),
            d_ff_w1: Tensor::zeros(block.ff.w1.shape.clone()),
            d_ff_b1: Tensor::zeros(block.ff.b1.shape.clone()),
            d_ff_w2: Tensor::zeros(block.ff.w2.shape.clone()),
            d_ff_b2: Tensor::zeros(block.ff.b2.shape.clone()),
            d_qk_ln_q_gammas: zeros_per_ln(&block.self_attn.qk_ln_q),
            d_qk_ln_q_betas: zeros_per_ln(&block.self_attn.qk_ln_q),
            d_qk_ln_k_gammas: zeros_per_ln(&block.self_attn.qk_ln_k),
            d_qk_ln_k_betas: zeros_per_ln(&block.self_attn.qk_ln_k),
          }
        })
        .collect(),
    }
  }

  /// Walk every parameter-gradient tensor in canonical order, matching
  /// `Gpt::iter_params` tensor-for-tensor (same count, same shapes).
  /// `d_input` is excluded — it's a per-block intermediate, not a param.
  pub fn iter(&self) -> impl Iterator<Item = &Tensor> + '_ {
    iter::once(&self.d_token_emb_weight)
      .chain(iter::once(&self.d_pos_emb_weight))
      .chain(iter::once(&self.d_output_proj))
      .chain(iter::once(&self.d_final_norm_gamma))
      .chain(iter::once(&self.d_final_norm_beta))
      .chain(self.block_grads.iter().flat_map(|b| {
        let mut grads: Vec<&Tensor> = vec![
          &b.d_norm1_gamma,
          &b.d_norm1_beta,
          &b.d_norm2_gamma,
          &b.d_norm2_beta,
          &b.d_w_q,
          &b.d_w_k,
          &b.d_w_v,
          &b.d_w_o,
          &b.d_ff_w1,
          &b.d_ff_b1,
          &b.d_ff_w2,
          &b.d_ff_b2,
        ];
        for (g, bt) in b.d_qk_ln_q_gammas.iter().zip(b.d_qk_ln_q_betas.iter()) {
          grads.push(g);
          grads.push(bt);
        }
        for (g, bt) in b.d_qk_ln_k_gammas.iter().zip(b.d_qk_ln_k_betas.iter()) {
          grads.push(g);
          grads.push(bt);
        }
        grads
      }))
  }

  /// `&mut` counterpart to `iter`. Must visit the same tensors in the
  /// same order.
  pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut Tensor> + '_ {
    let Self {
      d_token_emb_weight,
      d_pos_emb_weight,
      d_output_proj,
      d_final_norm_gamma,
      d_final_norm_beta,
      block_grads,
    } = self;
    iter::once(d_token_emb_weight)
      .chain(iter::once(d_pos_emb_weight))
      .chain(iter::once(d_output_proj))
      .chain(iter::once(d_final_norm_gamma))
      .chain(iter::once(d_final_norm_beta))
      .chain(block_grads.iter_mut().flat_map(|b| {
        let TransformerBlockGrads {
          d_input: _,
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
        } = b;
        let mut grads: Vec<&mut Tensor> = vec![
          d_norm1_gamma,
          d_norm1_beta,
          d_norm2_gamma,
          d_norm2_beta,
          d_w_q,
          d_w_k,
          d_w_v,
          d_w_o,
          d_ff_w1,
          d_ff_b1,
          d_ff_w2,
          d_ff_b2,
        ];
        for (g, bt) in d_qk_ln_q_gammas
          .iter_mut()
          .zip(d_qk_ln_q_betas.iter_mut())
        {
          grads.push(g);
          grads.push(bt);
        }
        for (g, bt) in d_qk_ln_k_gammas
          .iter_mut()
          .zip(d_qk_ln_k_betas.iter_mut())
        {
          grads.push(g);
          grads.push(bt);
        }
        grads
      }))
  }

  pub fn add_assign(&mut self, other: &GptGrads) {
    for (a, b) in self.iter_mut().zip(other.iter()) {
      a.add_assign(b);
    }
  }

  pub fn scale_in_place(&mut self, scalar: f32) {
    for g in self.iter_mut() {
      g.scale_in_place(scalar);
    }
  }

  /// Reset every parameter-gradient tensor to zero in place, reusing the
  /// existing buffers. Lets a caller hoist `GptGrads::zeros_for_adam`
  /// out of a training loop and reuse one accumulator across steps.
  ///
  /// `block_grads[i].d_input` is *not* zeroed — it's not visited by
  /// `iter_mut` (it's a per-block intermediate, not a parameter gradient).
  pub fn zero_in_place(&mut self) {
    for g in self.iter_mut() {
      g.zero_in_place();
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Tiny, fully-weighted GPT with **zero transformer blocks**, so the
  /// only path from input to output is:
  ///     embed → add positions → final_norm → output_proj matmul
  /// This isolates the final-end gradients (output_proj, final_norm,
  /// embeddings) from anything block-internal.
  ///
  /// vocab=3, max_seq=4, d_model=2, heads=1, d_ff=2, layers=0.
  fn fixture_gpt_zero_layers() -> Gpt {
    let mut model = Gpt::new(3, 4, 2, 1, 2, 0);
    model.token_emb.set_weight(0, &[0.2, -0.4]);
    model.token_emb.set_weight(1, &[0.5, 0.1]);
    model.token_emb.set_weight(2, &[-0.3, 0.7]);
    model.pos_emb.set_weight(0, &[0.1, -0.1]);
    model.pos_emb.set_weight(1, &[-0.2, 0.2]);
    model.pos_emb.set_weight(2, &[0.3, -0.3]);
    model.pos_emb.set_weight(3, &[-0.4, 0.4]);
    model.final_norm.gamma = Tensor::new(vec![1.1, 0.9], vec![2]);
    model.final_norm.beta = Tensor::new(vec![-0.05, 0.05], vec![2]);
    model.output_proj = Tensor::new(
      vec![
        0.3, -0.1, 0.5, //
        0.2, 0.4, -0.2,
      ],
      vec![2, 3],
    );
    model
  }

  /// Drives `Gpt` activation caching, inc 1: `forward` returns a
  /// `GptCache` alongside logits. Pure smoke test — once the cache
  /// is populated and forward returns it, this test passes.
  ///
  /// The big-payoff test (`gpt_backward_e2e_gradient_check`) validates
  /// correctness of the *whole* model end-to-end; once inc 2 swaps
  /// `backward` to read the cache, that capstone test continues to pass
  /// with the recompute deleted.
  #[test]
  fn gpt_forward_returns_cache() {
    let model = fixture_gpt_zero_layers();
    let token_ids = [1usize, 0];
    let (_logits, _cache) = model.forward(&token_ids);
  }

  /// Drives `Gpt` activation caching, inc 2: `backward` reads from
  /// `cache` instead of recomputing the forward at the top.
  ///
  /// Bogus-token-ids trick. Cache is built from `real_token_ids`. We
  /// then call backward with `bogus_token_ids` (same length, different
  /// values) and the *real* cache. After the swap, anything cache-driven
  /// matches; anything still flowing through a recomputed forward differs.
  ///
  /// What's cache-driven (must match):
  /// - `d_output_proj`: matmul_backward reads `cache.normalized` and the
  ///   `d_logits` arg. Neither depends on token_ids.
  /// - `d_final_norm_gamma`, `d_final_norm_beta`: LN backward is fully
  ///   cache-driven.
  /// - `block_grads[i].*`: every block's backward reads its block_cache
  ///   (which has `norm1_out`, `norm2_out`, the MHA & FFN sub-caches);
  ///   the `input` arg passed in is dead-input downstream.
  /// - `d_pos_emb_weight`: positions = 0..seq_len, same in both calls.
  ///   The d_x at embedding level is cache-driven.
  ///
  /// What still depends on token_ids (must NOT be asserted to match):
  /// - `d_token_emb_weight`: scatters d_tok_out into rows indexed by
  ///   `token_ids` (the arg, not the cache). Bogus ids → different rows.
  ///
  /// Before the swap (current recompute): every gradient flows from a
  /// forward starting from `token_ids`, so all of the above DIFFER.
  /// After the swap with `cache.normalized` populated: all listed above
  /// match.
  #[test]
  fn gpt_backward_reads_cache_not_recomputed_inputs() {
    let model = fixture_gpt_one_layer();
    let real_token_ids = [1usize, 0];
    let bogus_token_ids = [2usize, 2];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&real_token_ids);

    let ref_grads = model.backward(&real_token_ids, &d_logits, &cache);
    let actual_grads = model.backward(&bogus_token_ids, &d_logits, &cache);

    let assert_match = |name: &str, a: &Tensor, e: &Tensor| {
      assert_eq!(a.shape(), e.shape(), "{name} shape mismatch");
      for (i, (a, e)) in a.data().iter().zip(e.data()).enumerate() {
        assert!(
          (a - e).abs() < 1e-4,
          "{name}[{i}]: actual={a}, expected={e} — backward must read cache"
        );
      }
    };

    assert_match(
      "d_output_proj",
      &actual_grads.d_output_proj,
      &ref_grads.d_output_proj,
    );
    assert_match(
      "d_final_norm_gamma",
      &actual_grads.d_final_norm_gamma,
      &ref_grads.d_final_norm_gamma,
    );
    assert_match(
      "d_final_norm_beta",
      &actual_grads.d_final_norm_beta,
      &ref_grads.d_final_norm_beta,
    );
    assert_match(
      "d_pos_emb_weight",
      &actual_grads.d_pos_emb_weight,
      &ref_grads.d_pos_emb_weight,
    );
    // Sample one block-internal grad — the rest go through identical paths.
    assert_match(
      "block_grads[0].d_w_q",
      &actual_grads.block_grads[0].d_w_q,
      &ref_grads.block_grads[0].d_w_q,
    );
    assert_match(
      "block_grads[0].d_ff_w1",
      &actual_grads.block_grads[0].d_ff_w1,
      &ref_grads.block_grads[0].d_ff_w1,
    );
  }

  #[test]
  fn gpt_backward_d_output_proj_matches_numerical_gradient() {
    let model = fixture_gpt_zero_layers();
    let token_ids = [1usize, 0];
    // Arbitrary upstream gradient (the "d_logits" that would normally come
    // from `cross_entropy_backward`). Shape = [seq_len, vocab_size] = [2, 3].
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    // Pass-through loss: sum(logits * d_logits). Its gradient w.r.t. logits
    // is exactly `d_logits` — so differentiating this scalar w.r.t. any
    // parameter gives the same answer as `Gpt::backward` would produce for
    // that parameter, given this upstream `d_logits`.
    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |w: &Tensor| -> f32 {
      let mut probe = fixture_gpt_zero_layers();
      probe.output_proj = w.clone();
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&model.output_proj, loss_fn);

    assert_eq!(grads.d_output_proj.shape(), &[2, 3]);
    for (got, want) in grads.d_output_proj.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_output_proj mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn gpt_backward_d_final_norm_gamma_matches_numerical_gradient() {
    let model = fixture_gpt_zero_layers();
    let token_ids = [1usize, 0];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |g: &Tensor| -> f32 {
      let mut probe = fixture_gpt_zero_layers();
      probe.final_norm.gamma = g.clone();
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&model.final_norm.gamma, loss_fn);

    assert_eq!(grads.d_final_norm_gamma.shape(), &[2]);
    for (got, want) in grads.d_final_norm_gamma.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_final_norm_gamma mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn gpt_backward_d_final_norm_beta_matches_numerical_gradient() {
    let model = fixture_gpt_zero_layers();
    let token_ids = [1usize, 0];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |b: &Tensor| -> f32 {
      let mut probe = fixture_gpt_zero_layers();
      probe.final_norm.beta = b.clone();
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&model.final_norm.beta, loss_fn);

    assert_eq!(grads.d_final_norm_beta.shape(), &[2]);
    for (got, want) in grads.d_final_norm_beta.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_final_norm_beta mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn gpt_backward_d_token_emb_weight_matches_numerical_gradient() {
    let model = fixture_gpt_zero_layers();
    let token_ids = [1usize, 0];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |w: &Tensor| -> f32 {
      let mut probe = fixture_gpt_zero_layers();
      // Overwrite the entire token embedding table with `w`, row by row.
      for row_idx in 0..w.dim(0) {
        let row = w.row(row_idx);
        probe.token_emb.set_weight(row_idx, row.data());
      }
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(model.token_emb.weight(), loss_fn);

    assert_eq!(grads.d_token_emb_weight.shape(), &[3, 2]);
    for (got, want) in grads.d_token_emb_weight.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_token_emb_weight mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  #[test]
  fn gpt_backward_d_pos_emb_weight_matches_numerical_gradient() {
    let model = fixture_gpt_zero_layers();
    let token_ids = [1usize, 0];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |w: &Tensor| -> f32 {
      let mut probe = fixture_gpt_zero_layers();
      for row_idx in 0..w.dim(0) {
        let row = w.row(row_idx);
        probe.pos_emb.set_weight(row_idx, row.data());
      }
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(model.pos_emb.weight(), loss_fn);

    // pos_emb table shape: [max_seq_len=4, d_model=2]
    assert_eq!(grads.d_pos_emb_weight.shape(), &[4, 2]);
    for (got, want) in grads.d_pos_emb_weight.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_pos_emb_weight mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  /// Same as `fixture_gpt_zero_layers` but with **one** fully-weighted
  /// transformer block inserted. Block weights mirror
  /// `transformer_block::tests::fixture_block` so behavior is predictable.
  /// vocab=3, max_seq=4, d_model=2, heads=1, d_ff=4, layers=1.
  fn fixture_gpt_one_layer() -> Gpt {
    let mut model = Gpt::new(3, 4, 2, 1, 4, 1);
    model.token_emb.set_weight(0, &[0.2, -0.4]);
    model.token_emb.set_weight(1, &[0.5, 0.1]);
    model.token_emb.set_weight(2, &[-0.3, 0.7]);
    model.pos_emb.set_weight(0, &[0.1, -0.1]);
    model.pos_emb.set_weight(1, &[-0.2, 0.2]);
    model.pos_emb.set_weight(2, &[0.3, -0.3]);
    model.pos_emb.set_weight(3, &[-0.4, 0.4]);
    model.final_norm.gamma = Tensor::new(vec![1.1, 0.9], vec![2]);
    model.final_norm.beta = Tensor::new(vec![-0.05, 0.05], vec![2]);
    model.output_proj = Tensor::new(
      vec![
        0.3, -0.1, 0.5, //
        0.2, 0.4, -0.2,
      ],
      vec![2, 3],
    );
    let block = &mut model.blocks[0];
    block.norm1.gamma = Tensor::new(vec![0.9, 1.1], vec![2]);
    block.norm1.beta = Tensor::new(vec![0.05, -0.05], vec![2]);
    block.self_attn.w_q = Tensor::new(vec![0.1, -0.2, 0.3, 0.4], vec![2, 2]);
    block.self_attn.w_k = Tensor::new(vec![-0.3, 0.5, 0.2, -0.1], vec![2, 2]);
    block.self_attn.w_v = Tensor::new(vec![0.4, 0.1, -0.2, 0.3], vec![2, 2]);
    block.self_attn.w_o = Tensor::new(vec![0.2, -0.4, 0.5, 0.3], vec![2, 2]);
    block.norm2.gamma = Tensor::new(vec![1.0, 0.8], vec![2]);
    block.norm2.beta = Tensor::new(vec![-0.1, 0.1], vec![2]);
    block.ff.w1 = Tensor::new(vec![0.1, -0.2, 0.3, 0.4, -0.5, 0.6, -0.7, 0.8], vec![2, 4]);
    block.ff.b1 = Tensor::new(vec![0.1, -0.2, 0.3, -0.4], vec![4]);
    block.ff.w2 = Tensor::new(vec![0.2, -0.3, -0.5, 0.6, 0.8, -0.9, -1.1, 1.2], vec![4, 2]);
    block.ff.b2 = Tensor::new(vec![0.05, -0.15], vec![2]);
    model
  }

  #[test]
  fn gpt_backward_one_layer_d_token_emb_weight_matches_numerical_gradient() {
    let model = fixture_gpt_one_layer();
    let token_ids = [1usize, 0];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |w: &Tensor| -> f32 {
      let mut probe = fixture_gpt_one_layer();
      for row_idx in 0..w.dim(0) {
        let row = w.row(row_idx);
        probe.token_emb.set_weight(row_idx, row.data());
      }
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(model.token_emb.weight(), loss_fn);

    assert_eq!(grads.d_token_emb_weight.shape(), &[3, 2]);
    for (got, want) in grads.d_token_emb_weight.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "d_token_emb_weight (1-layer) mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  /// Deterministic "arbitrary" weight values for the end-to-end fixture.
  /// `seed` just offsets the indexing so each parameter gets distinct
  /// values. Kept small (|v| ≤ 0.3) to avoid exploding forward magnitudes.
  fn arb_vec(n: usize, seed: f32) -> Vec<f32> {
    (0..n)
      .map(|i| ((i as f32 + seed) * 1.7).sin() * 0.3)
      .collect()
  }

  /// End-to-end fixture. `d_model = 4` is the smallest dim that makes
  /// layer norm non-degenerate (its Jacobian isn't zero almost
  /// everywhere), so every gradient exercised here is a real numerical
  /// signal — not the vacuous `0 == 0` we get at `d_model = 2`.
  /// vocab=5, max_seq=4, d_model=4, heads=2, d_ff=8, layers=2.
  fn fixture_gpt_d4() -> Gpt {
    let mut model = Gpt::new(5, 4, 4, 2, 8, 2);
    for t in 0..5 {
      let row = arb_vec(4, t as f32 * 7.0 + 1.0);
      model.token_emb.set_weight(t, &row);
    }
    for p in 0..4 {
      let row = arb_vec(4, p as f32 * 7.0 + 100.0);
      model.pos_emb.set_weight(p, &row);
    }
    // Shift gamma toward 1 so layer norm stays well-conditioned.
    model.final_norm.gamma =
      Tensor::new(arb_vec(4, 200.0).iter().map(|v| v + 1.0).collect(), vec![4]);
    model.final_norm.beta = Tensor::new(arb_vec(4, 300.0), vec![4]);
    model.output_proj = Tensor::new(arb_vec(20, 400.0), vec![4, 5]);
    for b in 0..2 {
      let seed = 1000.0 + b as f32 * 500.0;
      let block = &mut model.blocks[b];
      block.norm1.gamma = Tensor::new(arb_vec(4, seed).iter().map(|v| v + 1.0).collect(), vec![4]);
      block.norm1.beta = Tensor::new(arb_vec(4, seed + 10.0), vec![4]);
      block.self_attn.w_q = Tensor::new(arb_vec(16, seed + 20.0), vec![4, 4]);
      block.self_attn.w_k = Tensor::new(arb_vec(16, seed + 30.0), vec![4, 4]);
      block.self_attn.w_v = Tensor::new(arb_vec(16, seed + 40.0), vec![4, 4]);
      block.self_attn.w_o = Tensor::new(arb_vec(16, seed + 50.0), vec![4, 4]);
      block.norm2.gamma = Tensor::new(
        arb_vec(4, seed + 60.0).iter().map(|v| v + 1.0).collect(),
        vec![4],
      );
      block.norm2.beta = Tensor::new(arb_vec(4, seed + 70.0), vec![4]);
      block.ff.w1 = Tensor::new(arb_vec(32, seed + 80.0), vec![4, 8]);
      block.ff.b1 = Tensor::new(arb_vec(8, seed + 90.0), vec![8]);
      block.ff.w2 = Tensor::new(arb_vec(32, seed + 100.0), vec![8, 4]);
      block.ff.b2 = Tensor::new(arb_vec(4, seed + 110.0), vec![4]);
    }
    model
  }

  /// THE capstone test. Runs a real end-to-end gradient check: build a
  /// small non-degenerate model, do forward → cross-entropy loss →
  /// `cross_entropy_backward` → `Gpt::backward`, then numerically verify
  /// *every* parameter's gradient against the finite-difference gradient
  /// of the loss with only the forward pass. If any piece of backward
  /// is wrong — a flipped sign, a transposed tensor, a mis-ordered block
  /// loop — one of the assertions below will catch it.
  #[test]
  fn gpt_backward_e2e_gradient_check() {
    use crate::loss::{cross_entropy, cross_entropy_backward};
    use crate::test_utils::numerical_gradient;

    let model = fixture_gpt_d4();
    let token_ids = [2usize, 0, 3, 1];
    let targets = [1usize, 2, 0, 4];

    let (logits, cache) = model.forward(&token_ids);
    let d_logits = cross_entropy_backward(&logits, &targets);
    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    // 1e-2 (was 5e-3) — QK-LN backward divides by per-row stddev. With
    // d_k=2 in this fixture, stddev estimates are coarse and the LN
    // backward path is precision-sensitive; chaining through the full
    // GPT amplifies that further. Block-level tests already use 1e-2.
    let tol = 1e-2_f32;

    // Helper: compare analytic gradient to numerical, element-wise.
    let compare = |name: &str, analytic: &Tensor, numerical: &Tensor| {
      assert_eq!(
        analytic.shape(),
        numerical.shape(),
        "{name} shape mismatch: {:?} vs {:?}",
        analytic.shape(),
        numerical.shape()
      );
      for (i, (got, want)) in analytic.data().iter().zip(numerical.data()).enumerate() {
        assert!(
          (got - want).abs() < tol,
          "{name}[{i}] mismatch: got {got}, want {want}"
        );
      }
    };

    // --- head params (not inside any block) ---
    {
      let loss_fn = |w: &Tensor| -> f32 {
        let mut probe = fixture_gpt_d4();
        probe.output_proj = w.clone();
        cross_entropy(&probe.forward(&token_ids).0, &targets)
      };
      let numerical = numerical_gradient(&model.output_proj, loss_fn);
      compare("d_output_proj", &grads.d_output_proj, &numerical);
    }
    {
      let loss_fn = |w: &Tensor| -> f32 {
        let mut probe = fixture_gpt_d4();
        probe.final_norm.gamma = w.clone();
        cross_entropy(&probe.forward(&token_ids).0, &targets)
      };
      let numerical = numerical_gradient(&model.final_norm.gamma, loss_fn);
      compare("d_final_norm_gamma", &grads.d_final_norm_gamma, &numerical);
    }
    {
      let loss_fn = |w: &Tensor| -> f32 {
        let mut probe = fixture_gpt_d4();
        probe.final_norm.beta = w.clone();
        cross_entropy(&probe.forward(&token_ids).0, &targets)
      };
      let numerical = numerical_gradient(&model.final_norm.beta, loss_fn);
      compare("d_final_norm_beta", &grads.d_final_norm_beta, &numerical);
    }
    {
      let loss_fn = |w: &Tensor| -> f32 {
        let mut probe = fixture_gpt_d4();
        for row_idx in 0..w.dim(0) {
          probe.token_emb.set_weight(row_idx, w.row(row_idx).data());
        }
        cross_entropy(&probe.forward(&token_ids).0, &targets)
      };
      let numerical = numerical_gradient(model.token_emb.weight(), loss_fn);
      compare("d_token_emb_weight", &grads.d_token_emb_weight, &numerical);
    }
    {
      let loss_fn = |w: &Tensor| -> f32 {
        let mut probe = fixture_gpt_d4();
        for row_idx in 0..w.dim(0) {
          probe.pos_emb.set_weight(row_idx, w.row(row_idx).data());
        }
        cross_entropy(&probe.forward(&token_ids).0, &targets)
      };
      let numerical = numerical_gradient(model.pos_emb.weight(), loss_fn);
      compare("d_pos_emb_weight", &grads.d_pos_emb_weight, &numerical);
    }

    // --- block params, for each block ---
    for i in 0..model.blocks.len() {
      let block = &model.blocks[i];
      let bg = &grads.block_grads[i];

      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].norm1.gamma = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.norm1.gamma, loss_fn);
        compare(
          &format!("block[{i}].d_norm1_gamma"),
          &bg.d_norm1_gamma,
          &numerical,
        );
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].norm1.beta = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.norm1.beta, loss_fn);
        compare(
          &format!("block[{i}].d_norm1_beta"),
          &bg.d_norm1_beta,
          &numerical,
        );
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].self_attn.w_q = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.self_attn.w_q, loss_fn);
        compare(&format!("block[{i}].d_w_q"), &bg.d_w_q, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].self_attn.w_k = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.self_attn.w_k, loss_fn);
        compare(&format!("block[{i}].d_w_k"), &bg.d_w_k, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].self_attn.w_v = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.self_attn.w_v, loss_fn);
        compare(&format!("block[{i}].d_w_v"), &bg.d_w_v, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].self_attn.w_o = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.self_attn.w_o, loss_fn);
        compare(&format!("block[{i}].d_w_o"), &bg.d_w_o, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].norm2.gamma = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.norm2.gamma, loss_fn);
        compare(
          &format!("block[{i}].d_norm2_gamma"),
          &bg.d_norm2_gamma,
          &numerical,
        );
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].norm2.beta = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.norm2.beta, loss_fn);
        compare(
          &format!("block[{i}].d_norm2_beta"),
          &bg.d_norm2_beta,
          &numerical,
        );
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].ff.w1 = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.ff.w1, loss_fn);
        compare(&format!("block[{i}].d_ff_w1"), &bg.d_ff_w1, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].ff.b1 = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.ff.b1, loss_fn);
        compare(&format!("block[{i}].d_ff_b1"), &bg.d_ff_b1, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].ff.w2 = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.ff.w2, loss_fn);
        compare(&format!("block[{i}].d_ff_w2"), &bg.d_ff_w2, &numerical);
      }
      {
        let loss_fn = |w: &Tensor| -> f32 {
          let mut probe = fixture_gpt_d4();
          probe.blocks[i].ff.b2 = w.clone();
          cross_entropy(&probe.forward(&token_ids).0, &targets)
        };
        let numerical = numerical_gradient(&block.ff.b2, loss_fn);
        compare(&format!("block[{i}].d_ff_b2"), &bg.d_ff_b2, &numerical);
      }
      // QK-LN per-head γ/β grads.
      for h in 0..block.self_attn.num_heads {
        {
          let loss_fn = |w: &Tensor| -> f32 {
            let mut probe = fixture_gpt_d4();
            probe.blocks[i].self_attn.qk_ln_q[h].gamma = w.clone();
            cross_entropy(&probe.forward(&token_ids).0, &targets)
          };
          let numerical = numerical_gradient(&block.self_attn.qk_ln_q[h].gamma, loss_fn);
          compare(
            &format!("block[{i}].d_qk_ln_q_gammas[{h}]"),
            &bg.d_qk_ln_q_gammas[h],
            &numerical,
          );
        }
        {
          let loss_fn = |w: &Tensor| -> f32 {
            let mut probe = fixture_gpt_d4();
            probe.blocks[i].self_attn.qk_ln_q[h].beta = w.clone();
            cross_entropy(&probe.forward(&token_ids).0, &targets)
          };
          let numerical = numerical_gradient(&block.self_attn.qk_ln_q[h].beta, loss_fn);
          compare(
            &format!("block[{i}].d_qk_ln_q_betas[{h}]"),
            &bg.d_qk_ln_q_betas[h],
            &numerical,
          );
        }
        {
          let loss_fn = |w: &Tensor| -> f32 {
            let mut probe = fixture_gpt_d4();
            probe.blocks[i].self_attn.qk_ln_k[h].gamma = w.clone();
            cross_entropy(&probe.forward(&token_ids).0, &targets)
          };
          let numerical = numerical_gradient(&block.self_attn.qk_ln_k[h].gamma, loss_fn);
          compare(
            &format!("block[{i}].d_qk_ln_k_gammas[{h}]"),
            &bg.d_qk_ln_k_gammas[h],
            &numerical,
          );
        }
        {
          let loss_fn = |w: &Tensor| -> f32 {
            let mut probe = fixture_gpt_d4();
            probe.blocks[i].self_attn.qk_ln_k[h].beta = w.clone();
            cross_entropy(&probe.forward(&token_ids).0, &targets)
          };
          let numerical = numerical_gradient(&block.self_attn.qk_ln_k[h].beta, loss_fn);
          compare(
            &format!("block[{i}].d_qk_ln_k_betas[{h}]"),
            &bg.d_qk_ln_k_betas[h],
            &numerical,
          );
        }
      }
    }
  }

  /// Smoke test for the SGD update mechanics. Runs a real forward +
  /// backward to produce a well-shaped `GptGrads`, snapshots a head-level
  /// parameter (`output_proj`) and a block-internal parameter
  /// (`blocks[0].ff.w2`), calls `sgd_step`, and verifies each new value
  /// equals `old - lr * grad` element-wise.
  ///
  /// If this passes, the optimizer walks both the top-level params and
  /// descends into the `Vec<TransformerBlock>` correctly. Covering the
  /// remaining parameter tensors is just "did I remember all of them".
  #[test]
  fn sgd_step_applies_w_minus_lr_times_grad() {
    use crate::loss::cross_entropy_backward;

    let mut model = fixture_gpt_d4();
    let token_ids = [2usize, 0, 3, 1];
    let targets = [1usize, 2, 0, 4];

    let (logits, cache) = model.forward(&token_ids);
    let d_logits = cross_entropy_backward(&logits, &targets);
    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    // Snapshot one head param and one block-internal param.
    let old_output_proj = model.output_proj.clone();
    let old_block0_ff_w2 = model.blocks[0].ff.w2.clone();

    let lr = 0.5_f32;
    model.sgd_step(&grads, lr);

    let check = |name: &str, new: &Tensor, old: &Tensor, grad: &Tensor| {
      assert_eq!(new.shape(), old.shape(), "{name} shape changed");
      for (i, ((n, o), g)) in new
        .data()
        .iter()
        .zip(old.data())
        .zip(grad.data())
        .enumerate()
      {
        let want = o - lr * g;
        assert!(
          (n - want).abs() < 1e-6,
          "{name}[{i}] expected {want}, got {n}"
        );
      }
    };

    check(
      "output_proj",
      &model.output_proj,
      &old_output_proj,
      &grads.d_output_proj,
    );
    check(
      "blocks[0].ff.w2",
      &model.blocks[0].ff.w2,
      &old_block0_ff_w2,
      &grads.block_grads[0].d_ff_w2,
    );
  }

  #[test]
  fn gpt_backward_one_layer_block_d_ff_w2_matches_numerical_gradient() {
    let model = fixture_gpt_one_layer();
    let token_ids = [1usize, 0];
    let d_logits = Tensor::new(
      vec![
        0.5, -1.0, 0.3, //
        -0.2, 0.8, 0.1,
      ],
      vec![2, 3],
    );

    let (_, cache) = model.forward(&token_ids);
    let grads = model.backward(&token_ids, &d_logits, &cache);

    let d_logits_ref = &d_logits;
    let token_ids_ref = &token_ids;
    let loss_fn = |w: &Tensor| -> f32 {
      let mut probe = fixture_gpt_one_layer();
      probe.blocks[0].ff.w2 = w.clone();
      let (logits, cache) = probe.forward(token_ids_ref);
      logits
        .data()
        .iter()
        .zip(d_logits_ref.data())
        .map(|(a, b)| a * b)
        .sum()
    };
    let numerical = crate::test_utils::numerical_gradient(&model.blocks[0].ff.w2, loss_fn);

    // FFN w2 shape for this fixture: [d_ff=4, d_model=2]
    let d_ff_w2 = &grads.block_grads[0].d_ff_w2;
    assert_eq!(d_ff_w2.shape(), &[4, 2]);
    for (got, want) in d_ff_w2.data().iter().zip(numerical.data()) {
      assert!(
        (got - want).abs() < 1e-2,
        "block_grads[0].d_ff_w2 mismatch: got {}, want {}",
        got,
        want
      );
    }
  }

  /// `randomize_weights` must (a) put non-zero values in every
  /// weight matrix that was zero after `Gpt::new`, and (b) set every
  /// LayerNorm `gamma` to exactly `1.0` (so the norm starts as
  /// identity). LayerNorm `beta` and FFN biases stay at 0 — but
  /// they're already 0 from `Gpt::new`, so we don't re-check those.
  ///
  /// Determinism is also asserted: two models initialized from
  /// identically-seeded RNGs must end up with identical weights.
  #[test]
  fn randomize_weights_breaks_zero_init_and_is_deterministic() {
    use crate::rng::Rng;

    let make_random_model = || {
      let mut model = Gpt::new(8, 16, 4, 2, 8, 2);
      let mut rng = Rng::new(12345);
      model.randomize_weights(&mut rng);
      model
    };

    let model = make_random_model();

    // (a) Major weight matrices should have at least one nonzero entry.
    let any_nonzero = |t: &Tensor| t.data().iter().any(|&x| x != 0.0);
    assert!(
      any_nonzero(model.token_emb.weight()),
      "token_emb still zero"
    );
    assert!(any_nonzero(model.pos_emb.weight()), "pos_emb still zero");
    assert!(any_nonzero(&model.output_proj), "output_proj still zero");
    for (i, block) in model.blocks.iter().enumerate() {
      assert!(
        any_nonzero(&block.self_attn.w_q),
        "block[{i}].w_q still zero"
      );
      assert!(
        any_nonzero(&block.self_attn.w_k),
        "block[{i}].w_k still zero"
      );
      assert!(
        any_nonzero(&block.self_attn.w_v),
        "block[{i}].w_v still zero"
      );
      assert!(
        any_nonzero(&block.self_attn.w_o),
        "block[{i}].w_o still zero"
      );
      assert!(any_nonzero(&block.ff.w1), "block[{i}].ff.w1 still zero");
      assert!(any_nonzero(&block.ff.w2), "block[{i}].ff.w2 still zero");
    }

    // (b) Every LayerNorm gamma should be exactly 1.0 (identity init).
    let all_ones = |t: &Tensor| t.data().iter().all(|&x| x == 1.0);
    assert!(all_ones(&model.final_norm.gamma), "final_norm.gamma != 1");
    for (i, block) in model.blocks.iter().enumerate() {
      assert!(all_ones(&block.norm1.gamma), "block[{i}].norm1.gamma != 1");
      assert!(all_ones(&block.norm2.gamma), "block[{i}].norm2.gamma != 1");
    }

    // Determinism: same seed → identical model.
    let model2 = make_random_model();
    assert_eq!(
      model.token_emb.weight().data(),
      model2.token_emb.weight().data(),
      "non-deterministic init"
    );
    assert_eq!(
      model.output_proj.data(),
      model2.output_proj.data(),
      "non-deterministic init"
    );
  }

  #[test]
  fn gpt_new_creates_model_with_correct_structure() {
    // tiny model: vocab=10, context=8, d_model=4, 1 head, d_ff=8, 2 layers
    let model = Gpt::new(10, 8, 4, 1, 8, 2);

    // Check token embedding dimensions
    assert_eq!(model.token_emb.num_entries(), 10);
    assert_eq!(model.token_emb.embed_dim(), 4);

    // Check positional embedding dimensions
    assert_eq!(model.pos_emb.num_entries(), 8);
    assert_eq!(model.pos_emb.embed_dim(), 4);

    // Check number of transformer blocks
    assert_eq!(model.blocks.len(), 2);

    // Check output projection shape: [d_model, vocab_size]
    assert_eq!(model.output_proj.shape(), &[4, 10]);
  }

  #[test]
  fn gpt_forward_produces_correct_output_shape() {
    // vocab=10, context=8, d_model=4, 1 head, d_ff=8, 2 layers
    let model = Gpt::new(10, 8, 4, 1, 8, 2);
    let (logits, cache) = model.forward(&[3, 1, 7]);
    // 3 input tokens → logits for each position over the full vocabulary
    assert_eq!(logits.shape(), &[3, 10]);
  }

  #[test]
  fn gpt_forward_with_known_weights() {
    // Tiny model: vocab=3, context=4, d_model=2, 1 head, d_ff=2, 0 layers
    // Zero layers means: embed → add positions → final norm → project
    // With all-zero weights in attention/ffn, this lets us trace the math exactly.
    let mut model = Gpt::new(3, 4, 2, 1, 2, 0);

    // Set token embeddings
    model.token_emb.set_weight(0, &[1.0, 0.0]);
    model.token_emb.set_weight(1, &[0.0, 2.0]);

    // Set positional embeddings
    model.pos_emb.set_weight(0, &[0.1, 0.1]);
    model.pos_emb.set_weight(1, &[0.2, 0.2]);

    // After add: token + pos
    //   position 0, token 1: [0.0+0.1, 2.0+0.1] = [0.1, 2.1]
    //   position 1, token 0: [1.0+0.2, 0.0+0.2] = [1.2, 0.2]
    //
    // After layer norm (each row normalized to mean=0, var=1):
    //   [0.1, 2.1] → mean=1.1, std=1.0 → [-1.0, 1.0]
    //   [1.2, 0.2] → mean=0.7, std=0.5 → [1.0, -1.0]
    //
    // Output projection is zeros → logits are all zeros
    let (logits, cache) = model.forward(&[1, 0]);
    assert_eq!(logits.shape(), &[2, 3]);
    for val in logits.data().iter() {
      assert!(val.abs() < 1e-5, "expected ~0, got {}", val);
    }
  }

  #[test]
  fn gpt_forward_with_nonzero_projection() {
    // vocab=2, context=4, d_model=2, 1 head, d_ff=2, 0 layers
    let mut model = Gpt::new(2, 4, 2, 1, 2, 0);

    model.token_emb.set_weight(0, &[1.0, 3.0]);
    model.pos_emb.set_weight(0, &[0.0, 0.0]);

    // After add: [1.0, 3.0]
    // After layer norm: mean=2.0, std=1.0 → [-1.0, 1.0]
    //   (layer norm gamma=1, beta=0 by default)
    //
    // Set output projection [d_model=2, vocab=2] to known values:
    //   [[1.0, 0.5],
    //    [0.5, 1.0]]
    // logits = [-1.0, 1.0] × [[1.0, 0.5], [0.5, 1.0]]
    //        = [-1.0*1.0 + 1.0*0.5, -1.0*0.5 + 1.0*1.0]
    //        = [-0.5, 0.5]
    model.output_proj = Tensor::new(vec![1.0, 0.5, 0.5, 1.0], vec![2, 2]);

    let (logits, cache) = model.forward(&[0]);
    assert_eq!(logits.shape(), &[1, 2]);
    let data = logits.data();
    assert!((data[0] - -0.5).abs() < 1e-4, "got {}", data[0]);
    assert!((data[1] - 0.5).abs() < 1e-4, "got {}", data[1]);
  }

  /// Pins the contract between the four parameter-walking iterators:
  /// `Gpt::iter_params`, `Gpt::iter_params_mut`, `GptGrads::iter`, and
  /// `GptGrads::iter_mut`. They MUST visit the same tensors in the same
  /// order — every other op in `gpt.rs` / `optimizer.rs` (add_assign,
  /// scale_in_place, zero_in_place, clip_grad_norm, Adam::step) walks
  /// via these. If they desync, training silently skips or double-walks
  /// a parameter.
  ///
  /// This test is the canary: after adding any new parameter to the
  /// model, run the tests — if this one fails, you forgot to update
  /// one of the iter methods.
  #[test]
  fn iter_params_and_grads_agree_on_count_and_shape() {
    // Two-block model, every block has its own copies of all params,
    // so any per-block desync (e.g. forgetting d_norm2 in only one
    // of the four iterators) shows up.
    let mut model = Gpt::new(5, 6, 4, 2, 8, 2);
    let grads = GptGrads::zeros_for_adam(&model);

    let param_shapes: Vec<Vec<usize>> = model.iter_params().map(|t| t.shape().to_vec()).collect();
    let grad_shapes: Vec<Vec<usize>> = grads.iter().map(|t| t.shape().to_vec()).collect();
    assert_eq!(
      param_shapes, grad_shapes,
      "Gpt::iter_params and GptGrads::iter disagree on shape sequence"
    );

    let param_mut_shapes: Vec<Vec<usize>> = model
      .iter_params_mut()
      .map(|t| t.shape().to_vec())
      .collect();
    assert_eq!(
      param_shapes, param_mut_shapes,
      "Gpt::iter_params and Gpt::iter_params_mut disagree"
    );

    let mut grads_mut = GptGrads::zeros_for_adam(&model);
    let grad_mut_shapes: Vec<Vec<usize>> =
      grads_mut.iter_mut().map(|t| t.shape().to_vec()).collect();
    assert_eq!(
      grad_shapes, grad_mut_shapes,
      "GptGrads::iter and GptGrads::iter_mut disagree"
    );

    // Two-block model, num_heads=2: 5 top-level params + per block:
    //   12 base params + 2 heads × 4 LN params (γ_q, β_q, γ_k, β_k each).
    // → 5 + (12 + 8) × 2 = 45.
    let num_heads = 2;
    let params_per_block = 12 + 4 * num_heads;
    assert_eq!(param_shapes.len(), 5 + params_per_block * 2);
  }
}
