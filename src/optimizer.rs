use core::f32;

use crate::gpt::{Gpt, GptGrads};
use crate::tensor::Tensor;

/// Adam optimizer — per-parameter adaptive learning rates with momentum
/// (1st moment) and second-moment running averages, plus bias correction.
///
/// Holds two full shadow copies of the model's parameter grad structure:
///   - `m` — exponentially-weighted moving average of gradients
///   - `v` — exponentially-weighted moving average of squared gradients
/// Both start at zero and mirror `GptGrads` tensor-for-tensor.
///
/// Also tracks `t` — the 1-based step counter used for bias correction.
/// It gets incremented once per call to `step`.
///
/// Standard hyperparameters are baked in: β₁ = 0.9, β₂ = 0.999, ε = 1e-8.
/// Only the learning rate is configurable.
///
/// Usage:
///
/// ```ignore
/// let mut adam = Adam::new(&model, 1e-3);
/// for _ in 0..num_steps {
///     let logits = model.forward(&inputs);
///     let loss = cross_entropy(&logits, &targets);
///     let d_logits = cross_entropy_backward(&logits, &targets);
///     let grads = model.backward(&inputs, &d_logits, &cache);
///     adam.step(&mut model, &grads);
/// }
/// ```
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Adam {
  pub lr: f32,
  pub m: GptGrads,
  pub v: GptGrads,
  pub t: usize,
  pub beta1: f32,
  pub beta2: f32,
  pub eps: f32,
}

impl Adam {
  /// Construct a fresh Adam state for `model`. Allocates zero-initialized
  /// `m` and `v` buffers matching every parameter tensor in the model,
  /// stores the learning rate, and sets `t = 0`.
  ///
  /// Uses the standard Adam defaults for β₁ (0.9), β₂ (0.999), ε (1e-8).
  pub fn new(model: &Gpt, lr: f32) -> Self {
    Adam {
      lr,
      m: GptGrads::zeros_for_adam(model),
      v: GptGrads::zeros_for_adam(model),
      t: 0,
      beta1: 0.9,
      beta2: 0.999,
      eps: 1.0e-8,
    }
  }

  /// One in-place Adam step across every parameter in the model.
  ///
  /// Increments `t`, then for each (param, grad, m_buf, v_buf) tuple
  /// delegates to `adam_step`. The set of parameters to walk is fixed
  /// and mirrors `GptGrads` exactly — token_emb, pos_emb, every block's
  /// (norm1, norm2, w_q, w_k, w_v, w_o, ff_w1, ff_b1, ff_w2, ff_b2),
  /// output_proj, final_norm. If a parameter gets skipped here, it
  /// stops training — that's the failure mode the test below catches.
  pub fn step(&mut self, model: &mut Gpt, grads: &GptGrads) {
    self.t += 1;
    adam_step(
      &mut model.token_emb.weight,
      &grads.d_token_emb_weight,
      &mut self.m.d_token_emb_weight,
      &mut self.v.d_token_emb_weight,
      self.t,
      self.lr,
      self.beta1,
      self.beta2,
      self.eps,
    );
    adam_step(
      &mut model.pos_emb.weight,
      &grads.d_pos_emb_weight,
      &mut self.m.d_pos_emb_weight,
      &mut self.v.d_pos_emb_weight,
      self.t,
      self.lr,
      self.beta1,
      self.beta2,
      self.eps,
    );
    adam_step(
      &mut model.output_proj,
      &grads.d_output_proj,
      &mut self.m.d_output_proj,
      &mut self.v.d_output_proj,
      self.t,
      self.lr,
      self.beta1,
      self.beta2,
      self.eps,
    );
    adam_step(
      &mut model.final_norm.gamma,
      &grads.d_final_norm_gamma,
      &mut self.m.d_final_norm_gamma,
      &mut self.v.d_final_norm_gamma,
      self.t,
      self.lr,
      self.beta1,
      self.beta2,
      self.eps,
    );
    adam_step(
      &mut model.final_norm.beta,
      &grads.d_final_norm_beta,
      &mut self.m.d_final_norm_beta,
      &mut self.v.d_final_norm_beta,
      self.t,
      self.lr,
      self.beta1,
      self.beta2,
      self.eps,
    );
    for (((block, grad), m), v) in model
      .blocks
      .iter_mut()
      .zip(&grads.block_grads)
      .zip(self.m.block_grads.iter_mut())
      .zip(self.v.block_grads.iter_mut())
    {
      adam_step(
        &mut block.norm1.gamma,
        &grad.d_norm1_gamma,
        &mut m.d_norm1_gamma,
        &mut v.d_norm1_gamma,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.norm1.beta,
        &grad.d_norm1_beta,
        &mut m.d_norm1_beta,
        &mut v.d_norm1_beta,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.norm2.gamma,
        &grad.d_norm2_gamma,
        &mut m.d_norm2_gamma,
        &mut v.d_norm2_gamma,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.norm2.beta,
        &grad.d_norm2_beta,
        &mut m.d_norm2_beta,
        &mut v.d_norm2_beta,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.self_attn.w_q,
        &grad.d_w_q,
        &mut m.d_w_q,
        &mut v.d_w_q,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.self_attn.w_k,
        &grad.d_w_k,
        &mut m.d_w_k,
        &mut v.d_w_k,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.self_attn.w_v,
        &grad.d_w_v,
        &mut m.d_w_v,
        &mut v.d_w_v,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.self_attn.w_o,
        &grad.d_w_o,
        &mut m.d_w_o,
        &mut v.d_w_o,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.ff.w1,
        &grad.d_ff_w1,
        &mut m.d_ff_w1,
        &mut v.d_ff_w1,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.ff.b1,
        &grad.d_ff_b1,
        &mut m.d_ff_b1,
        &mut v.d_ff_b1,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.ff.w2,
        &grad.d_ff_w2,
        &mut m.d_ff_w2,
        &mut v.d_ff_w2,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
      adam_step(
        &mut block.ff.b2,
        &grad.d_ff_b2,
        &mut m.d_ff_b2,
        &mut v.d_ff_b2,
        self.t,
        self.lr,
        self.beta1,
        self.beta2,
        self.eps,
      );
    }
  }
}

/// Learning rate schedule: linear warmup, then cosine decay to zero.
///
/// The standard transformer LR recipe. Three phases:
///
/// ```text
///                 peak_lr┤      ╱‾‾╲
///                        │     ╱    ╲
///                        │    ╱      ╲__
///                      0 ┤___╱           ‾‾───___
///                         0  warmup            total
/// ```
///
/// - **Warmup** (`0 ≤ step ≤ warmup_steps`):
///     `lr = peak_lr · step / warmup_steps`.
///   Linear ramp from 0 up to `peak_lr`.
///
/// - **Cosine decay** (`warmup_steps < step ≤ total_steps`):
///     `progress = (step − warmup_steps) / (total_steps − warmup_steps)`
///     `lr       = peak_lr · 0.5 · (1 + cos(π · progress))`.
///   Smooth decay from `peak_lr` down to 0; half-cosine (starts flat,
///   accelerates, ends flat) is gentler than linear at both ends.
///
/// - **Post-training** (`step > total_steps`): `lr = 0`.
///
/// Why warmup: Adam's bias-corrected moment estimates are computed from
/// very few steps of history early on, so the implied "adaptive" LR is
/// noisy. Starting small lets `m` and `v` stabilize before we take full
/// steps. Why decay: near convergence, large steps oscillate around the
/// minimum; shrinking LR lets the model settle into it.
///
/// Typical warmup is 1–10% of total steps; `peak_lr ≈ 1e-3` for Adam.
///
/// Use `warmup_steps = 0` to skip warmup (starts at `peak_lr` at step 0).
pub fn lr_schedule(step: usize, warmup_steps: usize, total_steps: usize, peak_lr: f32) -> f32 {
  if step <= warmup_steps && warmup_steps > 0 {
    peak_lr * step as f32 / warmup_steps as f32
  } else if step <= total_steps {
    let progress = (step - warmup_steps) as f32 / (total_steps - warmup_steps) as f32;
    peak_lr * 0.5 * (1.0 + (f32::consts::PI * progress).cos())
  } else {
    0.0
  }
}

/// One in-place Adam update for a single parameter tensor.
///
/// Applies the Adam formula:
///
/// ```text
///   m ← β₁·m + (1 − β₁)·g
///   v ← β₂·v + (1 − β₂)·g²
///   m̂ = m / (1 − β₁^t)
///   v̂ = v / (1 − β₂^t)
///   w ← w − lr · m̂ / (√v̂ + ε)
/// ```
///
/// Mutates `w`, `m`, `v` in place. `t` is the 1-based step counter
/// (pass `1` on the first call, `2` on the second, …) — the bias
/// corrections `(1 − β^t)` would be zero at `t=0` and blow up the update.
///
/// All four tensors (`w`, `grad`, `m`, `v`) must share the same shape.
pub fn adam_step(
  w: &mut Tensor,
  grad: &Tensor,
  m: &mut Tensor,
  v: &mut Tensor,
  t: usize,
  lr: f32,
  beta1: f32,
  beta2: f32,
  eps: f32,
) {
  *m = m.scale(beta1).add(&grad.scale(1.0 - beta1));
  *v = v.scale(beta2).add(&grad.mul(grad).scale(1.0 - beta2));
  let m_hat = m.scale(1.0 / (1.0 - beta1.powi(t as i32)));
  let v_hat = v.scale(1.0 / (1.0 - beta2.powi(t as i32)));
  let x: Vec<_> = v_hat.data.iter().map(|v| v.sqrt() + eps).collect();
  let new_w: Vec<f32> = w
    .data
    .iter()
    .zip(m_hat.data.iter())
    .zip(v_hat.data.iter())
    .map(|((wi, mi), vi)| wi - lr * mi / (vi.sqrt() + eps))
    .collect();
  *w = Tensor::new(new_w, w.shape().to_vec());
}

/// Cap the global L2 norm of every gradient in `grads` at `max_norm`.
///
/// Computes `total_norm = √(Σ gᵢ²)` across every element of every tensor
/// in the `GptGrads` tree. If `total_norm > max_norm`, scales every
/// tensor in place by `max_norm / total_norm`. If it's already under the
/// threshold, leaves the gradients untouched.
///
/// Returns the *pre-clip* `total_norm` so callers can log it — spikes in
/// the unclipped norm are a common signal of training instability even
/// when the clip itself keeps the resulting step well-behaved.
///
/// Why a single *global* norm rather than per-tensor clipping: scaling
/// each tensor to its own budget would change the relative magnitudes
/// between parameters, which rotates the gradient direction. Scaling
/// every tensor by the same factor preserves direction and only shrinks
/// magnitude — exactly the property that makes "clip then step" safe.
///
/// The set of tensors traversed here must match `Adam::step` tensor-for-
/// tensor. If either side skips a parameter, the two views of "the
/// gradient" diverge and clipping silently lets that parameter spike
/// past the threshold.
pub fn clip_grad_norm(grads: &mut GptGrads, max_norm: f32) -> f32 {
  let mut acc = 0.0;
  grads
    .d_token_emb_weight
    .data
    .iter()
    .for_each(|v| acc += v * v);
  grads
    .d_pos_emb_weight
    .data
    .iter()
    .for_each(|v| acc += v * v);
  grads
    .d_final_norm_gamma
    .data
    .iter()
    .for_each(|v| acc += v * v);
  grads
    .d_final_norm_beta
    .data
    .iter()
    .for_each(|v| acc += v * v);
  grads.d_output_proj.data.iter().for_each(|v| acc += v * v);
  grads.block_grads.iter().for_each(|block| {
    block.d_norm1_gamma.data.iter().for_each(|v| acc += v * v);
    block.d_norm1_beta.data.iter().for_each(|v| acc += v * v);
    block.d_w_q.data.iter().for_each(|v| acc += v * v);
    block.d_w_k.data.iter().for_each(|v| acc += v * v);
    block.d_w_v.data.iter().for_each(|v| acc += v * v);
    block.d_w_o.data.iter().for_each(|v| acc += v * v);
    block.d_norm2_gamma.data.iter().for_each(|v| acc += v * v);
    block.d_norm2_beta.data.iter().for_each(|v| acc += v * v);
    block.d_ff_w1.data.iter().for_each(|v| acc += v * v);
    block.d_ff_w2.data.iter().for_each(|v| acc += v * v);
    block.d_ff_b1.data.iter().for_each(|v| acc += v * v);
    block.d_ff_b2.data.iter().for_each(|v| acc += v * v);
  });

  let total_norm = acc.sqrt();
  if total_norm > max_norm {
    let scale = max_norm / total_norm;
    grads
      .d_token_emb_weight
      .data
      .iter_mut()
      .for_each(|v| *v *= scale);
    grads
      .d_pos_emb_weight
      .data
      .iter_mut()
      .for_each(|v| *v *= scale);
    grads
      .d_final_norm_gamma
      .data
      .iter_mut()
      .for_each(|v| *v *= scale);
    grads
      .d_final_norm_beta
      .data
      .iter_mut()
      .for_each(|v| *v *= scale);
    grads
      .d_output_proj
      .data
      .iter_mut()
      .for_each(|v| *v *= scale);
    grads.block_grads.iter_mut().for_each(|block| {
      block
        .d_norm1_gamma
        .data
        .iter_mut()
        .for_each(|v| *v *= scale);
      block.d_norm1_beta.data.iter_mut().for_each(|v| *v *= scale);
      block.d_w_q.data.iter_mut().for_each(|v| *v *= scale);
      block.d_w_k.data.iter_mut().for_each(|v| *v *= scale);
      block.d_w_v.data.iter_mut().for_each(|v| *v *= scale);
      block.d_w_o.data.iter_mut().for_each(|v| *v *= scale);
      block
        .d_norm2_gamma
        .data
        .iter_mut()
        .for_each(|v| *v *= scale);
      block.d_norm2_beta.data.iter_mut().for_each(|v| *v *= scale);
      block.d_ff_w1.data.iter_mut().for_each(|v| *v *= scale);
      block.d_ff_w2.data.iter_mut().for_each(|v| *v *= scale);
      block.d_ff_b1.data.iter_mut().for_each(|v| *v *= scale);
      block.d_ff_b2.data.iter_mut().for_each(|v| *v *= scale);
    });
  }

  total_norm
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::loss::{cross_entropy, cross_entropy_backward};
  use crate::training::make_training_pair;

  /// Integration test: Adam must overfit a single fixed (inputs, targets)
  /// pair. If `Adam::step` correctly updates every parameter the way
  /// `Gpt::sgd_step` does, the loss must strictly decrease every step on
  /// a small enough model.
  ///
  /// Parallels `loss_decreases_over_repeated_train_steps` in
  /// `training.rs`, but with Adam in place of SGD. Failure modes:
  ///   - Forgot to wire some parameter into `Adam::step` (loss plateaus
  ///     or decreases unevenly depending on which param was missed).
  ///   - Forgot to increment `t` (bias correction breaks, v̂ blows up on
  ///     first step).
  ///   - Mixed up `m` and `v` buffers across parameters (Adam diverges).
  ///
  /// Adam's standard `lr = 1e-3` is ~100× smaller than SGD's 0.1: the
  /// per-parameter `1/√v̂` rescaling already makes the effective step
  /// much larger than the bare `lr` suggests. Using a bigger `lr` here
  /// risks overshoot on the later steps.
  #[test]
  fn adam_reduces_loss_over_repeated_steps() {
    use crate::gpt::Gpt;

    let vocab_size = 4;
    let d_model = 4;
    let max_seq = 8;
    let mut model = Gpt::new(vocab_size, max_seq, d_model, 1, 8, 1);

    // Same deterministic non-zero init the SGD test uses — breaks the
    // all-zero fixed point so there are real gradients flowing.
    let init = |i: usize| -> f32 { ((i as f32 + 1.0) * 1.7).sin() * 0.2 };
    for t in 0..vocab_size {
      let row: Vec<f32> = (0..d_model).map(|i| init(t * d_model + i)).collect();
      model.token_emb.set_weight(t, &row);
    }
    for p in 0..max_seq {
      let row: Vec<f32> = (0..d_model).map(|i| init(100 + p * d_model + i)).collect();
      model.pos_emb.set_weight(p, &row);
    }
    let op: Vec<f32> = (0..d_model * vocab_size).map(|i| init(200 + i)).collect();
    model.output_proj = Tensor::new(op, vec![d_model, vocab_size]);

    let tokens = [3, 1, 2, 0, 3];
    let (inputs, targets) = make_training_pair(&tokens);

    let lr = 1e-3;
    let mut adam = Adam::new(&model, lr);

    // First step: compute initial loss, then update.
    let (logits, cache) = model.forward(&inputs);
    let mut prev = cross_entropy(&logits, &targets);
    let d_logits = cross_entropy_backward(&logits, &targets);
    let grads = model.backward(&inputs, &d_logits, &cache);
    adam.step(&mut model, &grads);

    for step in 1..10 {
      let (logits, cache) = model.forward(&inputs);
      let cur = cross_entropy(&logits, &targets);
      assert!(
        cur < prev,
        "step {step}: loss did not decrease ({prev} → {cur})"
      );
      let d_logits = cross_entropy_backward(&logits, &targets);
      let grads = model.backward(&inputs, &d_logits, &cache);
      adam.step(&mut model, &grads);
      prev = cur;
    }
  }

  /// Wiring check: after one Adam step, *every* learnable parameter
  /// must have moved from its initial value. Fails fast and loud if
  /// `Adam::step` forgets any tensor, whereas `adam_reduces_loss_…` is
  /// too permissive — on a small model, updating just the embeddings
  /// alone can drop loss, masking skipped parameters.
  ///
  /// On Adam's very first step with zero-initialized moments, the
  /// bias-corrected ratio `m̂/√v̂` simplifies to `sign(g)`, so every
  /// parameter with a non-zero gradient moves by exactly `lr` in
  /// magnitude. Use a non-zero init everywhere so every parameter
  /// gets a non-zero gradient flowing to it.
  #[test]
  fn adam_step_updates_every_parameter() {
    use crate::gpt::Gpt;
    use crate::rng::Rng;

    let vocab_size = 4;
    let d_model = 4;
    let max_seq = 8;
    let mut model = Gpt::new(vocab_size, max_seq, d_model, 1, 8, 2);
    // `randomize_weights` breaks symmetry on every weight matrix (but
    // leaves LayerNorm γ at zero, which would zero out gradients
    // downstream). Bump γ to 1.0 by hand so the norms behave as the
    // identity on the first step and gradients flow through every
    // parameter.
    let mut rng = Rng::new(42);
    model.randomize_weights(&mut rng);
    for block in model.blocks.iter_mut() {
      block.norm1.gamma = Tensor::ones(vec![d_model]);
      block.norm2.gamma = Tensor::ones(vec![d_model]);
    }
    model.final_norm.gamma = Tensor::ones(vec![d_model]);

    // Snapshot every parameter's raw data, paired with a human-readable
    // name so a failure tells you exactly which tensor stayed put.
    let snapshot = |m: &Gpt| -> Vec<(String, Vec<f32>)> {
      let mut v = vec![
        ("token_emb".into(), m.token_emb.weight.data.clone()),
        ("pos_emb".into(), m.pos_emb.weight.data.clone()),
        ("output_proj".into(), m.output_proj.data.clone()),
        ("final_norm.gamma".into(), m.final_norm.gamma.data.clone()),
        ("final_norm.beta".into(), m.final_norm.beta.data.clone()),
      ];
      for (i, b) in m.blocks.iter().enumerate() {
        v.push((format!("block{i}.norm1.gamma"), b.norm1.gamma.data.clone()));
        v.push((format!("block{i}.norm1.beta"), b.norm1.beta.data.clone()));
        v.push((format!("block{i}.norm2.gamma"), b.norm2.gamma.data.clone()));
        v.push((format!("block{i}.norm2.beta"), b.norm2.beta.data.clone()));
        v.push((format!("block{i}.w_q"), b.self_attn.w_q.data.clone()));
        v.push((format!("block{i}.w_k"), b.self_attn.w_k.data.clone()));
        v.push((format!("block{i}.w_v"), b.self_attn.w_v.data.clone()));
        v.push((format!("block{i}.w_o"), b.self_attn.w_o.data.clone()));
        v.push((format!("block{i}.ff.w1"), b.ff.w1.data.clone()));
        v.push((format!("block{i}.ff.b1"), b.ff.b1.data.clone()));
        v.push((format!("block{i}.ff.w2"), b.ff.w2.data.clone()));
        v.push((format!("block{i}.ff.b2"), b.ff.b2.data.clone()));
      }
      v
    };

    let before = snapshot(&model);

    // One Adam step.
    let tokens = [3, 1, 2, 0, 3];
    let (inputs, targets) = make_training_pair(&tokens);
    let (logits, cache) = model.forward(&inputs);
    let d_logits = cross_entropy_backward(&logits, &targets);
    let grads = model.backward(&inputs, &d_logits, &cache);
    let mut adam = Adam::new(&model, 1e-3);
    adam.step(&mut model, &grads);

    let after = snapshot(&model);
    for ((name, pre), (_, post)) in before.iter().zip(after.iter()) {
      assert_ne!(
        pre, post,
        "parameter `{name}` did not change after Adam step — is it wired into Adam::step?"
      );
    }
  }

  /// Hand-computed checkpoints across every phase of the LR schedule.
  ///
  /// Setup: `warmup_steps = 10`, `total_steps = 100`, `peak_lr = 0.1`.
  ///
  /// Phase boundaries:
  ///   step 0   → 0.0                       (start of warmup)
  ///   step 5   → 0.05                      (halfway through warmup, linear)
  ///   step 10  → 0.1                       (peak, end of warmup)
  ///
  /// Cosine decay from step 10 to step 100:
  ///   step 55  → progress = 45/90 = 0.5
  ///              lr = 0.1 · 0.5 · (1 + cos(π · 0.5))
  ///                 = 0.1 · 0.5 · (1 + 0)
  ///                 = 0.05
  ///   step 100 → progress = 1.0
  ///              lr = 0.1 · 0.5 · (1 + cos(π))
  ///                 = 0.1 · 0.5 · (1 − 1)
  ///                 = 0.0
  ///
  /// Past end of training:
  ///   step 150 → 0.0
  #[test]
  fn lr_schedule_hits_expected_values_at_phase_boundaries() {
    let warmup = 10;
    let total = 100;
    let peak = 0.1_f32;

    let eq = |a: f32, b: f32| (a - b).abs() < 1e-6;

    // Warmup phase: linear 0 → peak.
    assert!(eq(lr_schedule(0, warmup, total, peak), 0.0));
    assert!(eq(lr_schedule(5, warmup, total, peak), 0.05));
    assert!(eq(lr_schedule(10, warmup, total, peak), 0.1));

    // Cosine decay phase.
    assert!(eq(lr_schedule(55, warmup, total, peak), 0.05));
    assert!(eq(lr_schedule(100, warmup, total, peak), 0.0));

    // Past end of training.
    assert!(eq(lr_schedule(150, warmup, total, peak), 0.0));
  }

  /// Hand-computed one-step Adam update on a 1-element tensor.
  ///
  /// Setup (standard Adam hyperparameters, zero initial moments):
  ///   w = [1.0], grad = [0.5], m = [0.0], v = [0.0]
  ///   t = 1, lr = 0.1, β₁ = 0.9, β₂ = 0.999, ε = 1e-8
  ///
  /// Walk through the formula:
  ///   m  = 0.9·0 + 0.1·0.5        = 0.05
  ///   v  = 0.999·0 + 0.001·0.25   = 0.00025
  ///   m̂ = 0.05    / (1 − 0.9^1)   = 0.05    / 0.1   = 0.5
  ///   v̂ = 0.00025 / (1 − 0.999^1) = 0.00025 / 0.001 = 0.25
  ///   update = lr · m̂ / (√v̂ + ε)
  ///          = 0.1 · 0.5 / (0.5 + 1e-8)
  ///          ≈ 0.1
  ///   w_new = 1.0 − 0.1 = 0.9
  ///
  /// Note the hallmark property of Adam's very first step from
  /// zero-initialized moments: the bias-corrected ratio m̂/√v̂
  /// simplifies to sign(g), so the step magnitude is exactly `lr`,
  /// independent of the gradient's size. That's by design — step 1
  /// is "one learning-rate nudge opposite the gradient," no matter
  /// how loud or quiet the gradient is. The per-parameter adaptation
  /// starts showing up on later steps as v accumulates real history.
  #[test]
  fn adam_step_matches_hand_computed_update() {
    let mut w = Tensor::new(vec![1.0], vec![1]);
    let grad = Tensor::new(vec![0.5], vec![1]);
    let mut m = Tensor::new(vec![0.0], vec![1]);
    let mut v = Tensor::new(vec![0.0], vec![1]);

    adam_step(&mut w, &grad, &mut m, &mut v, 1, 0.1, 0.9, 0.999, 1e-8);

    // w updated by ~lr in the direction opposite the gradient.
    assert!((w.data[0] - 0.9).abs() < 1e-5, "w = {}", w.data[0]);
    // Moment buffers updated in place.
    assert!((m.data[0] - 0.05).abs() < 1e-7, "m = {}", m.data[0]);
    assert!((v.data[0] - 0.00025).abs() < 1e-7, "v = {}", v.data[0]);
  }

  /// Hand-computed gradient clip on a `GptGrads` tree where almost
  /// everything is zero except two surgically-placed values that live
  /// in *different* parts of the tree (a top-level embedding grad and a
  /// block-internal weight grad). With `3² + 4² = 25 → total_norm = 5`,
  /// clipping at `max_norm = 1.0` should:
  ///
  ///   - return `5.0` (the pre-clip norm)
  ///   - scale each non-zero element by `1/5 = 0.2`:
  ///       d_token_emb_weight[0]: 3.0 → 0.6
  ///       block_grads[0].d_w_q[0]: 4.0 → 0.8
  ///   - leave every other (already-zero) tensor untouched
  ///
  /// Failure modes this catches:
  ///   - Norm computed over only part of the tree (final value too low,
  ///     scaling factor too large, parameters still over budget).
  ///   - Scaling applied to only part of the tree (some grads stay big
  ///     while others shrink — the relative direction of the gradient
  ///     gets distorted, which is exactly what global clipping is meant
  ///     to avoid).
  ///   - Returned value is the *post-clip* norm (a common bug — the
  ///     point of returning it is logging the spike, not the floor).
  #[test]
  fn clip_grad_norm_scales_when_total_norm_exceeds_threshold() {
    use crate::gpt::Gpt;

    let model = Gpt::new(2, 4, 2, 1, 2, 1);
    let mut grads = GptGrads::zeros_for_adam(&model);

    grads.d_token_emb_weight.data[0] = 3.0;
    grads.block_grads[0].d_w_q.data[0] = 4.0;

    let norm = clip_grad_norm(&mut grads, 1.0);

    assert!((norm - 5.0).abs() < 1e-6, "pre-clip norm = {norm}");
    assert!(
      (grads.d_token_emb_weight.data[0] - 0.6).abs() < 1e-6,
      "token_emb[0] = {}",
      grads.d_token_emb_weight.data[0]
    );
    assert!(
      (grads.block_grads[0].d_w_q.data[0] - 0.8).abs() < 1e-6,
      "w_q[0] = {}",
      grads.block_grads[0].d_w_q.data[0]
    );

    // Untouched tensors must still be zero — if they're non-zero, the
    // clipper is reading uninitialized memory or scaling the wrong thing.
    assert!(grads.d_pos_emb_weight.data.iter().all(|&x| x == 0.0));
    assert!(grads.d_final_norm_gamma.data.iter().all(|&x| x == 0.0));
    assert!(grads.d_final_norm_beta.data.iter().all(|&x| x == 0.0));
    assert!(grads.d_output_proj.data.iter().all(|&x| x == 0.0));
    assert!(grads.block_grads[0].d_ff_w2.data.iter().all(|&x| x == 0.0));
  }

  /// No-op branch: when the gradient's global norm is already under
  /// `max_norm`, every gradient must come back exactly as it went in,
  /// and the returned norm still reflects the actual (un-clipped) value
  /// so it stays useful as a diagnostic.
  ///
  /// Same surgical setup as the scaling test (`3² + 4² = 25 → norm = 5`),
  /// but `max_norm = 10.0` puts us comfortably above the threshold.
  ///
  /// Failure modes this catches:
  ///   - Always-scale bug (forgetting the `if total_norm > max_norm`
  ///     guard) — every grad would shrink by `max_norm/total_norm`,
  ///     which here would silently halve them on every training step.
  ///   - Returning `max_norm` (or `total_norm.min(max_norm)`) instead
  ///     of the raw `total_norm` on the no-op path — a logger reading
  ///     the return value would never see the actual gradient size,
  ///     defeating the point of returning it.
  #[test]
  fn clip_grad_norm_is_noop_when_total_norm_under_threshold() {
    use crate::gpt::Gpt;

    let model = Gpt::new(2, 4, 2, 1, 2, 1);
    let mut grads = GptGrads::zeros_for_adam(&model);

    grads.d_token_emb_weight.data[0] = 3.0;
    grads.block_grads[0].d_w_q.data[0] = 4.0;

    let norm = clip_grad_norm(&mut grads, 10.0);

    // Returned norm is the *actual* (un-clipped) gradient norm, even
    // though no scaling was applied.
    assert!((norm - 5.0).abs() < 1e-6, "norm = {norm}");

    // Every value must be unchanged.
    assert_eq!(grads.d_token_emb_weight.data[0], 3.0);
    assert_eq!(grads.block_grads[0].d_w_q.data[0], 4.0);
    assert!(grads.d_pos_emb_weight.data.iter().all(|&x| x == 0.0));
    assert!(grads.d_final_norm_gamma.data.iter().all(|&x| x == 0.0));
    assert!(grads.d_final_norm_beta.data.iter().all(|&x| x == 0.0));
    assert!(grads.d_output_proj.data.iter().all(|&x| x == 0.0));
    assert!(grads.block_grads[0].d_ff_w2.data.iter().all(|&x| x == 0.0));
  }
}
