# Stage 11: Optimizer & Training Loop

## What we built

The first moment this model actually **learns**. Every stage before this produced a
static artifact: a tokenizer, a forward pass, a loss, gradients. This stage adds the
two pieces that turn "produces gradients" into "improves over time":

1. An SGD step that applies `w -= lr * grad` to every parameter.
2. A training step that composes `forward → cross_entropy → cross_entropy_backward →
   Gpt::backward → sgd_step` into one call.

The payoff is a single integration test that holds `(inputs, targets)` fixed and runs
`train_step` ten times in a row — the loss strictly decreases every step. That's the
canonical "overfit one batch" smoke test. If any sign is flipped, any gradient is
mis-shaped, any parameter is missed in the optimizer, the curve wobbles or plateaus.

- **`Gpt::sgd_step(&mut self, grads: &GptGrads, lr: f32)`** (`src/gpt.rs`) — walks
  `self` and `grads` in lockstep and assigns `w = w.sub(&grad.scale(lr))` to every
  parameter tensor. 5 head-level tensors (`output_proj`, `final_norm.gamma/beta`,
  `token_emb.weight`, `pos_emb.weight`) plus 12 tensors per block iterated via
  `self.blocks.iter_mut().zip(&grads.block_grads)`. Direct field assignment
  everywhere — all the inner fields (`Embedding::weight`, `LayerNorm::gamma`/`beta`,
  `SelfAttention::w_q/k/v/o`, `FeedForward::w1/b1/w2/b2`) are already `pub`, so no
  struct reconstruction is needed.

- **`sgd_step_applies_w_minus_lr_times_grad` test** (`src/gpt.rs`, `#[cfg(test)]`) —
  a narrow mechanical check. Runs a real forward + backward on `fixture_gpt_d4` to
  produce a properly-shaped `GptGrads`, snapshots `output_proj` and
  `blocks[0].ff.w2` (one head-level param, one block-internal param), calls
  `sgd_step`, verifies each new tensor equals `old - lr * grad` element-wise. Proves
  the *mechanism* of the update on two representative parameters; the exhaustive
  correctness check comes from the loss-decreases test that follows.

- **`train_step(&mut Gpt, &[usize], &[usize], f32) -> f32`** (`src/training.rs`) —
  one training iteration, 5 lines. Returns the loss *before* the step (convention:
  that's the number plotted on a training curve). Body:

  ```rust
  let logits = model.forward(inputs);
  let loss = cross_entropy(&logits, targets);
  let d_logits = cross_entropy_backward(&logits, targets);
  let grads = model.backward(inputs, &d_logits);
  model.sgd_step(&grads, lr);
  loss
  ```

- **`loss_decreases_over_repeated_train_steps` test** (`src/training.rs`,
  `#[cfg(test)]`) — the capstone for this stage. Builds a tiny 1-layer model with
  deterministic small non-zero init (see "zero-init fixed point" below), fixes a
  single `(inputs, targets)` pair, calls `train_step` ten times, asserts the loss
  strictly decreases at every step. This is the first moment in the project that the
  whole pipeline — tokenizer output → embeddings → transformer → loss → gradients →
  weight update — runs end-to-end in a feedback loop.

## Build order

1. **Stub `Gpt::sgd_step` with `todo!()` body + a narrow failing test.** Test
   checks only `output_proj` (head-level) and `blocks[0].ff.w2` (block-internal)
   against `old - lr * grad`. Two representative parameters are enough to drive
   the structural pattern; missing a remaining parameter is a trivial extension,
   not a design question. Green after implementing the 17-tensor walk.

2. **Caught a subtle bug in the implementation: missing `.scale(lr)` on
   `final_norm.gamma` and `final_norm.beta`.** The two-parameter spot-check
   didn't cover those. Would have shown up as wobbling loss in the next step;
   was caught by code review.

3. **Stub `train_step` and the `loss_decreases_over_repeated_train_steps`
   test.** Had to reason about weight initialization: a freshly-constructed
   `Gpt` has all-zero token/pos embeddings and all-zero `output_proj`, which is
   a degenerate fixed point where every gradient computes to zero (see below).
   Test breaks symmetry by setting small non-zero values on embeddings and
   `output_proj` only; attention/FFN can stay at zero because their residual
   connections make zero-init behave as identity. Green on first run.

## Struggles and lessons

- **Missed `.scale(lr)` on `final_norm` updates.** Pure copy-paste slip — the
  surrounding block loop was using `.scale(lr)` on every update but the two
  final_norm lines forgot it. The narrow `sgd_step` test only spot-checked
  `output_proj` and `blocks[0].ff.w2`, so it didn't catch the bug. In general,
  "forgot a step on one of 17 near-identical lines" is exactly the class of bug
  narrow spot-checks miss. The loss-decreases test would have caught it (at
  `lr=0.1`, the `final_norm` params would take 10× steps and perturb the loss
  curve), but it's the kind of thing that produces subtle training
  instability rather than outright failure. **Lesson:** when a test checks 2 of
  17 parallel cases, the untested 15 are on the honor system. A full-coverage
  test would have been safer; the loss-decreases test is a decent substitute
  since any mis-scaling manifests as non-monotonic loss.

- **The zero-init fixed point.** A freshly-constructed `Gpt` has all-zero
  weights everywhere. Forward pass: embeddings are zero → input to every block
  is zero → LayerNorm of zero is zero (with gamma=1, beta=0 defaults it's
  `0/√ε = 0`) → attention and FFN produce zero (any matmul with a zero weight
  is zero) → residuals are `zero + zero = zero` → final logits are
  `zero × output_proj = zero`. Backward: `d_output_proj = normalized.T @
  d_logits = zero @ d_logits = zero`; `d_normalized = d_logits @ output_proj.T
  = d_logits @ zero = zero`. Every upstream gradient bottoms out at zero. The
  model is literally stuck at the origin forever. The training test *must*
  initialize at least `token_emb`, `pos_emb`, and `output_proj` to non-zero
  values to escape. (This is why real models use Xavier/He init — not just a
  convergence speed trick.)

- **"Do I need to dive into and recreate each sub-struct?"** No. Every field on
  `Embedding`, `LayerNorm`, `SelfAttention`, `FeedForward` was already `pub`
  from earlier stages, so the update is just `block.norm1.gamma =
  block.norm1.gamma.sub(&grad.d_norm1_gamma.scale(lr))` with no intermediate
  struct construction anywhere. Briefly went down a path of
  `Embedding { weight: ... }` before realizing the simpler pattern.

## Discussions

- **Why loss must strictly decrease on a fixed batch.** With a small enough
  learning rate, gradient descent on a smooth loss surface is guaranteed to
  decrease the loss at every step — the first-order Taylor expansion
  `L(w - lr·g) ≈ L(w) - lr·|g|²` says that a step of size `lr` in the direction
  `-g` changes the loss by approximately `-lr·|g|²`, which is strictly negative
  whenever the gradient is non-zero. This only holds for small enough `lr`; too
  large and the quadratic term `O(lr²)` dominates and the linear decrease
  disappears. On a fixed batch, this gives a crisp testable invariant: strictly
  monotonic decrease, step after step. On a batched/random training regimen,
  different batches have different loss surfaces, so the curve bounces — you
  have to look at the moving average.

- **Why this single test catches so much.** The loss-decreases test isn't
  testing "is the gradient correct?" (we already proved that in Stage 10c) — it's
  testing "is the gradient used correctly?" Specifically: (1) does the sign of
  the update point downhill, i.e. is it `w -= lr·g` and not `w += lr·g`? (2) is
  every parameter actually being updated, or are some silently ignored? (3) is
  the learning rate applied uniformly? A sign flip, a missed parameter, or a
  mis-scaled update all manifest as non-monotonic loss — either immediate
  oscillation (sign flip), a slow plateau (missed parameter), or slow
  instability (mis-scaled updates). One test, three failure modes caught.

- **The GptGrads↔Gpt structural symmetry.** Every parameter tensor in `Gpt` has
  exactly one matching tensor in `GptGrads`, same shape. The optimizer is
  therefore just a `zip` over two parallel structures. This is not a coincidence
  — it's the shape that the chain rule forces. Frameworks like PyTorch hide this
  by attaching a `.grad` attribute directly to each parameter, eliminating the
  parallel struct, but conceptually it's the same thing. The hand-written
  mirror here makes the relationship explicit.

- **Pre-step vs post-step loss.** `train_step` returns the loss computed on the
  weights *before* the update. This is the conventional choice because the
  returned loss is what that update *is optimizing* — if the loss at step N is
  `L_N`, then the gradient at step N was the derivative of `L_N`, and step N's
  update was the response to `L_N`. Logging pre-step loss gives you a monotonic
  view of "what the optimizer was seeing." Post-step loss is one iteration
  ahead, and for a sanity check of "did this step help?" you'd need to subtract
  consecutive values. Either is defensible; pre-step is standard.

- **SGD is the simplest optimizer.** Every "fancier" optimizer (momentum, Adam,
  AdamW, Lion, …) is `w -= lr · something`, where `something` is a smoothed,
  rescaled, or accumulated version of the raw gradient. Momentum adds
  exponential averaging to the gradient direction. Adam adds per-parameter
  adaptive learning rates based on running second moments. AdamW adds
  weight-decay decoupled from the gradient. But the structure `w -= lr · g'`
  never changes. We're doing raw-gradient SGD here — good enough to learn, and
  the cleanest possible baseline.

- **Why zero-init doesn't work in practice.** The fixed-point degeneracy in the
  test is not a quirk of this toy codebase; it's the reason every modern neural
  net uses non-zero random initialization (Xavier, He, etc.). If weights are
  zero, gradients collapse to zero, the model is permanently stuck. If all
  weights are the same non-zero value, every neuron in a layer computes the
  same thing and receives the same gradient — symmetric parameters update in
  lockstep and the model behaves as if it had width 1. Non-zero random init
  breaks symmetry across parameters and provides the small perturbations that
  let the gradient signal differentiate them.

## File structure

No new files. Stage 11 landed as:

- `src/gpt.rs` — gained `Gpt::sgd_step` method + `sgd_step_applies_w_minus_lr_times_grad`
  test.
- `src/training.rs` — gained `train_step` function +
  `loss_decreases_over_repeated_train_steps` test. Imports updated to pull in
  `Gpt` and `cross_entropy`/`cross_entropy_backward` via `use crate::loss::*`.
