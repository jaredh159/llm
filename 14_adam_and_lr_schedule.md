# Stage 14: Adam & Learning Rate Schedule

## What we built

Two pieces that together replace vanilla SGD with the standard modern-LLM
optimizer stack:

1. **Adam optimizer** — per-parameter adaptive learning rates driven by running
   averages of the gradient (1st moment, `m`) and the squared gradient (2nd
   moment, `v`), plus bias correction for the zero-initialized buffers. Replaces
   `Gpt::sgd_step`'s "one global `lr` for every parameter" with "every
   parameter effectively gets its own LR derived from its own gradient history."
2. **Learning rate schedule** — linear warmup (0 → peak over the first `N`
   steps) followed by cosine decay back to zero. A pure `fn(step) -> f32`
   that the training loop calls each iteration to set `adam.lr`.

Concretely, the new code:

- **`src/optimizer.rs` (new file, ~470 lines with tests).** Three public items:
  - **`adam_step(w, grad, m, v, t, lr, β₁, β₂, ε)`** — the per-tensor primitive.
    Given one parameter and its (grad, m-buffer, v-buffer, step count, hyperparams),
    performs one in-place Adam update. Element-wise everywhere — no matmul.
  - **`struct Adam`** — stateful orchestrator. Holds `lr`, `β₁`, `β₂`, `ε`, `t`,
    plus two full `GptGrads` shadow buffers (`m` and `v`). Two methods:
    `new(&Gpt, lr)` allocates zero-init buffers matching every parameter's
    shape; `step(&mut Gpt, &GptGrads)` increments `t` and walks every
    parameter calling `adam_step`.
  - **`lr_schedule(step, warmup_steps, total_steps, peak_lr) -> f32`** — pure
    function. Returns `peak_lr * step/warmup` in warmup phase, half-cosine
    decay from `peak_lr` to `0` in decay phase, `0` past the end.

- **`src/training.rs`:** added `train_step_adam(&mut Gpt, &[usize], &[usize], &mut Adam) -> f32`,
  the Adam parallel of the existing `train_step`. Identical skeleton
  (`forward → cross_entropy → cross_entropy_backward → backward → step`)
  with the last line swapped to `adam.step(...)`.

- **`src/gpt.rs`:** `GptGrads` fields promoted from private to `pub` (so `Adam`
  in a separate module can read/write them), plus a new `GptGrads::zeros_for_adam(&Gpt)`
  constructor that allocates a shape-matched all-zeros `GptGrads` by reading
  every parameter's `.shape` off the model.

- **`src/bin/train.rs`:** `Adam` + `lr_schedule` wired into the training
  binary. Added two constants (`PEAK_LR`, `WARMUP_STEPS`), construct `Adam`
  once after `randomize_weights`, update `adam.lr` from `lr_schedule` at the
  top of every loop iteration, and swapped the step call from `train_step`
  to `train_step_adam`.

**Tests** (all in `optimizer.rs` unless noted):

- `adam_step_matches_hand_computed_update` — scalar Adam formula check on a
  1-element tensor, one step, all intermediate values hand-computed.
- `adam_step_updates_every_parameter` — wiring check: after one Adam step,
  every parameter must have moved. Fails with a named pointer at the first
  unwired tensor.
- `adam_reduces_loss_over_repeated_steps` — integration: Adam must
  monotonically decrease loss when overfitting a single batch (parallel to
  the existing SGD equivalent in `training.rs`).
- `lr_schedule_hits_expected_values_at_phase_boundaries` — hand-computed
  checkpoints at the start of warmup, middle of warmup, end of warmup,
  middle of decay, end of decay, and post-end.
- `adam_plus_windowed_sampling_reduces_loss` (in `training.rs`) — Adam's
  end-to-end training check mirroring the existing SGD version.

## Build order

1. **Taught Adam conceptually before writing any code.** Three pieces built
   up one at a time: momentum (smoothed first moment), adaptive per-parameter
   LR (division by `√v̂`), bias correction (to de-bias the zero-init buffers
   early on). Landed the formula:

   ```
   m ← β₁·m + (1 − β₁)·g
   v ← β₂·v + (1 − β₂)·g²
   m̂ = m / (1 − β₁^t)
   v̂ = v / (1 − β₂^t)
   w ← w − lr · m̂ / (√v̂ + ε)
   ```

   with defaults `β₁ = 0.9`, `β₂ = 0.999`, `ε = 1e-8`, `lr = 1e-3`. All
   operations element-wise — the optimizer never does matmul.

2. **Wrote `adam_step` (free function) with a one-element hand-computed
   test.** Scalar `w = 1.0`, `grad = 0.5`, `t = 1`, standard hyperparams.
   Walked through every intermediate value in the test comment. The
   hallmark property I called out: at `t = 1` with zero initial moments,
   `m̂ / √v̂ = sign(g)`, so the step magnitude is *exactly* `lr` regardless
   of gradient size. Good sanity check: if the result comes out anything
   other than `0.9`, the bias correction is wrong.

3. **Hit f32 catastrophic cancellation on the `v` assertion.** First test
   run failed with `v = 0.00024999678` vs expected `0.00025`, tolerance
   `< 1e-9`. Cause: `(1 - β₂) = (1 - 0.999)` in f32 isn't exactly
   `0.001` — it's `0.0009999...`, because `0.999` can't be exactly
   represented. This is classic catastrophic cancellation, subtracting
   two nearly-equal numbers. Loosened tolerance to `< 1e-7` and the test
   went green. **Noted in comments** for future tests with `β ≈ 1`.

4. **Introduced the `Adam` struct.** Wrote the scaffold with empty body
   (user fills in fields per learning protocol), plus stubs for `new` and
   `step` with `todo!()`. Integration test at the same time:
   `adam_reduces_loss_over_repeated_steps` — overfit a single batch with
   Adam, assert monotone decrease.

5. **Made `GptGrads` fields `pub`.** Originally private, consistent with
   `Gpt` having pub fields but not `GptGrads`. Moving `Adam` to its own
   module meant we needed access to `GptGrads` internals; flipping
   visibility was one small consistent change.

6. **Added `GptGrads::zeros_for_adam(&Gpt)` helper.** `Adam::new` needs to
   allocate `m` and `v` buffers matching every parameter's shape. Baked
   the shape-walk into a constructor on `GptGrads` rather than inlining
   it into `Adam::new` — keeps "which tensors exist and what shapes they
   are" co-located with the struct that defines them.

   **Wart we accepted:** `GptGrads` contains `block_grads[i].d_input`,
   which is a *data* gradient (flows between blocks during backward),
   not a *parameter* gradient. It has no natural zero shape to mirror
   because its shape depends on `seq_len` at forward-time. We use
   `Tensor::zeros(vec![1])` as a placeholder — Adam never reads it.
   The cleaner fix (a dedicated `AdamState` struct with only the
   parameter tensors) was more code for a tiny gain; the placeholder
   was fine.

7. **Implemented `Adam::step`.** `self.t += 1`, then ~15 calls to
   `adam_step`, one per parameter in the model. Verbose (each call
   takes 9 arguments) but straightforward. The integration test passed
   after wiring *just* `token_emb`.

8. **The wiring test caught what the integration test missed.** The
   integration test (overfit-single-batch, loss decreases) passes even
   with only the embeddings wired — on a vocab-4 model, updating
   embeddings alone carries enough signal. Wrote a strictly stronger
   test `adam_step_updates_every_parameter`: snapshot every parameter's
   `.data` before and after one Adam step, `assert_ne!` each pair with
   a named error message. Red until every `adam_step` call is in place,
   then green — tight feedback loop for grinding through the ~15-call
   walk.

9. **Added `train_step_adam` wrapper.** Mirror of `train_step` in
   `training.rs`, six lines, differs only on the final step call.
   Integration test `adam_plus_windowed_sampling_reduces_loss`
   parallels the existing SGD equivalent — random init, windowed
   sampling from a repeating stream, monotone loss reduction bound
   (< initial/2 within 200 steps).

10. **Wrote `lr_schedule`.** Three phases — linear warmup, cosine decay,
    post-end zero — with a hand-computed test hitting every phase
    boundary (`step 0 → 0`, `step warmup → peak`, `step mid-warmup →
    peak/2`, `step mid-decay → peak/2` via `cos(π/2) = 0`, `step total →
    0`, `step > total → 0`).

11. **Integer-division bug on first implementation.** The `progress`
    calculation in the decay phase did `(step - warmup) / (total - warmup)`
    with all `usize` operands — returns `0` unless `step ≥ 2·warmup`
    (with our numbers, unless step ≥ 20). Fix: cast to `f32` before
    dividing. One-line change, test went green.

12. **Wired both into `bin/train.rs`.** Added `PEAK_LR = 1e-3` and
    `WARMUP_STEPS = NUM_STEPS / 10` constants. Constructed `Adam` once
    after `randomize_weights`. In the loop, `adam.lr = lr_schedule(...)`
    before each `train_step_adam` call. Ran the full training binary
    and compared loss trajectory against the SGD baseline.

## Results

**Adam alone broke the SGD plateau but not as dramatically as hoped.** SGD
bottomed out ~5.5–6.0 (perplexity ~244). Adam pushed it into the 4.x range
— real improvement, but not the "2–3 loss" territory that would indicate
the optimizer was the entire blocker. The LR schedule on top of Adam was
a roughly lateral move: slightly smoother loss curve, no meaningful
reduction in the floor.

Honest read: the plateau at this point is dominated by **model capacity**,
not optimizer quality. A 4-layer, `d_model=64` transformer simply cannot
represent 107KB of 19th-century theological prose below some floor, no
matter what optimizer you point at it. The right plateau-breaker from
here is more parameters (larger `D_MODEL` / `NUM_LAYERS`) and/or higher
peak LR (`3e-3` to `5e-3`, with warmup cushioning the start). Both are
now unblocked — but both cost more wall time per step, and Stage 15
(performance) needs to land first before that iteration loop is tolerable.

## Struggles and lessons

- **Catastrophic cancellation is real at `β ≈ 1`.** Adam's `β₂ = 0.999`
  means `(1 - β₂)` subtracts two nearly-equal f32 numbers, losing ~3
  decimal digits of precision. Doesn't hurt training in practice (the
  noise is orders of magnitude below any real gradient signal), but it
  bites unit tests that compare against hand-computed exact values.
  **Lesson:** when writing tests for Adam-like algorithms, f32 tolerance
  on intermediate values should be `1e-5` to `1e-7`, not `1e-9`. The
  math says exact; the arithmetic says "close enough."

- **Loss-decreases tests are weaker than you think.** The existing
  `loss_decreases_over_repeated_train_steps` is a great *general*
  integration test, but on a small-enough model it cannot distinguish
  "every parameter is wired correctly" from "the embeddings alone are
  wired." I had to write a second, focused test
  (`adam_step_updates_every_parameter`) specifically to verify every
  tensor moves. **Lesson:** "integration tests" often test less than
  they appear to. When wiring up a fanout (every parameter participates
  in every step), write an explicit fanout test with a per-item
  assertion — don't rely on downstream aggregates catching missing
  items.

- **Adam plateaus don't tell you what's wrong.** The plateau in the
  4.x range could mean (a) capacity, (b) LR in wrong neighborhood,
  (c) data distribution saturated for this context length, (d) noisy
  single-sample gradients, or (e) something subtle in the code. Adam
  didn't clarify — it just moved the plateau. The only honest
  next-step decision is "add more capacity and see if loss moves" —
  but that costs 10 minutes per experiment, which is why Stage 15
  (performance) is now the binding constraint on progress, not
  another optimizer tweak.

- **LR schedules are less magic than the name suggests.** On small
  models with short training (≤ 5000 steps), neither warmup nor decay
  makes a dramatic difference. Warmup's job is "don't diverge in the
  first few hundred steps" — but if plain Adam at `lr=1e-3` already
  trains stably, warmup isn't rescuing anything. Cosine decay's job is
  "smaller steps near convergence to settle into the minimum" — but
  if you're plateauing because the model can't fit the data, smaller
  steps don't help. **Lesson:** schedules are responsible-engineering
  moves (you'll want them when you scale up and do need them) but
  they don't break plateaus caused by capacity or LR magnitude. Don't
  expect them to.

- **"Dictating the implementation in chat" is still spoiling.** In the
  middle of this stage I scaffolded `train_step_adam` and then wrote
  "Your implementation is identical to `train_step` with one swap:
  replace `model.sgd_step(&grads, lr)` with `adam.step(model, &grads)`."
  That's exactly the sentence the feedback memory says not to write.
  The user called it out; I updated the memory with a specific
  "counts as spoiling even when short" note. The operating rule: if
  the hint *names the actual call expression* the user is meant to
  type, you've told them the answer. Hints belong in stub comments,
  not prose narration.

- **`usize` integer division in physics-like formulas is a trap.**
  `(step - warmup) / (total - warmup)` looks fine algebraically and
  type-checks in Rust, but returns `0` for most inputs because all
  three operands are `usize` and the numerator is smaller than the
  denominator. Same failure mode as Stage 13's three-bugs-of-`usize`
  — the compiler can't catch it because the *type* is right; only the
  semantics are wrong. **Lesson:** when implementing any ratio, fraction,
  or progress fraction, cast the numerator to `f32` *before* the
  division. Make it habit: `(a - b) as f32 / (c - d) as f32`.

## Discussions

- **Why the free function stays alongside the struct.** We ended up
  with both `adam_step` (per-tensor primitive) and `Adam::step`
  (stateful orchestrator). This isn't redundancy — it's a clean
  separation between "the Adam update formula applied to one tensor"
  (pure, testable, no model knowledge) and "the walk across every
  parameter in the model" (stateful, Gpt-specific, mostly boilerplate).
  The SGD equivalent didn't need the split because the per-tensor
  update is one line (`w.sub(grad.scale(lr))`); Adam's is six lines
  with four hyperparameters, so factoring it out earns its keep.

- **`m̂` and `v̂` are transient; `m` and `v` are persistent.** The
  bias-corrected hats are computed fresh each step, used once for the
  `w` update, then thrown away. The raw `m` and `v` stay raw — they're
  the running statistical estimates, and corrupting them with the
  bias correction would compound the correction every step. The
  discipline to hold: never write the hatted values back into the
  buffers. The struct holds `m` and `v`; the locals in `adam_step`
  hold `m_hat` and `v_hat`.

- **Adam treats every scalar parameter independently.** No shape
  logic, no broadcasting, no matmul in the optimizer. A million-parameter
  tensor is just a million 1D optimization problems. This is why
  `adam_step` can iterate over `Tensor::data` (the flat `Vec<f32>`)
  and apply the same scalar formula at every index — the matrix/tensor
  structure only matters during forward and backward.

- **Why the standard transformer schedule is warmup + cosine decay.**
  Warmup exists because bias-corrected Adam moments are unreliable
  early — `m̂ / √v̂` amplifies noise in the first dozens of steps,
  producing wild updates. Starting with `lr → 0` lets the moment
  buffers stabilize before updates have real magnitude. Cosine decay
  (half-cosine from peak to zero) is smoother than linear at both
  ends: starts flat (so you stay at peak LR through the useful mid-phase),
  ends flat (so the final steps are genuinely tiny, settling into the
  minimum). Every serious LLM training recipe uses some variant of
  this — GPT-2, GPT-3, T5, LLaMA, Chinchilla.

- **How real labs de-risk $100M training runs.** Scaling laws (Kaplan
  2020, Chinchilla 2022) make loss-vs-compute predictable across
  orders of magnitude — train many small models, fit a power law,
  extrapolate. µ-Parameterization (Yang 2021) lets you tune LR on a
  small proxy model and apply it directly at the target scale
  unchanged. Community-hardened recipes (Adam with specific β
  values, cosine decay, weight decay 0.1, gradient clipping at 1.0)
  are load-bearing — deviations are taken with care. Above that,
  in-flight instrumentation (loss, gradient norm per layer,
  checkpointing every 30 minutes, auto-rollback on loss spikes)
  catches what the prep didn't. At our scale, we can just try things
  and re-run — the expensive-HP-search problem is exclusively a scale
  problem.

- **The dead `LR` constant wart in `bin/train.rs`.** The first wire-up
  left a leftover `const LR = 0.005` that was passed to `Adam::new`
  but then immediately overwritten by `lr_schedule(0, ...) = 0.0` on
  iteration 0 of the loop — so `0.005` was never actually read by
  anything. The lesson: when retrofitting a new mechanism (LR schedule)
  over an old one (fixed LR), delete the old constant. Two lr-shaped
  constants where only one is load-bearing is a future-maintenance
  trap. Cleaned up in the stage's final commit.

- **Step 0 is always a no-op under this schedule.** `lr_schedule(0, …) = 0`
  by construction. The first logged loss is the randomly-initialized
  model's loss — unchanged by any "training." Worth knowing when
  eyeballing the first few log lines, and worth including the step
  number and current `lr` in log messages so the schedule's effect is
  visible in real time.

## File structure

- **New:** `src/optimizer.rs` — `Adam` struct, `adam_step` primitive,
  `lr_schedule` pure function, and five tests covering formula
  correctness, wiring completeness, and integration behavior.
- **Modified:** `src/gpt.rs` — `GptGrads` fields promoted to `pub`;
  added `GptGrads::zeros_for_adam(&Gpt)` constructor for
  shape-matched zero buffers.
- **Modified:** `src/training.rs` — added `train_step_adam` Adam parallel
  of `train_step`, plus the `adam_plus_windowed_sampling_reduces_loss`
  integration test.
- **Modified:** `src/bin/train.rs` — wired `Adam` and `lr_schedule`
  into the training binary, added `PEAK_LR` and `WARMUP_STEPS`
  constants, swapped `train_step` → `train_step_adam`.
- **Modified:** `src/lib.rs` — registered the new `optimizer` module.
