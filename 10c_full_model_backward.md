# Stage 10c: Full Model Backward

## What we built

A single `Gpt::backward` that walks the entire model in reverse — output
projection matmul → final layer norm → each transformer block (reverse order,
per-block input cached during the forward replay) → add_backward split →
embedding-table scatter — and produces a gradient for every learnable parameter
in one call. The decisive validation is a **capstone end-to-end gradient check**:
build a small non-degenerate model, run real `forward → cross_entropy →
cross_entropy_backward → Gpt::backward`, then verify every returned gradient
matches the finite-difference numerical gradient computed from only the forward
function. When that passes, backprop is done.

- **`GptGrads`** (`src/gpt.rs`) — named struct with one field per top-level
  parameter (`d_output_proj`, `d_final_norm_gamma/beta`, `d_token_emb_weight`,
  `d_pos_emb_weight`) plus a `Vec<TransformerBlockGrads>` holding per-block
  gradients. Grew field-by-field test by test; ended the stage with 5 head
  fields + a `block_grads` vec.

- **`Gpt::backward`** (`src/gpt.rs`) — the wiring. Structure mirrors
  `Gpt::forward` in reverse:
  1. **Replay forward** with a twist: snapshot each block's input into a
     `Vec<Tensor>` *before* calling `block.forward` on it, so the backward loop
     has each block's `input` arg available. Continue through final_norm to
     produce `normalized`.
  2. `matmul_backward(normalized, output_proj, d_logits)` → `(d_normalized, d_output_proj)`.
  3. `final_norm.backward(x_final, d_normalized)` → `(d_x, d_gamma, d_beta)`.
  4. Reverse block loop: `for (i, block) in self.blocks.iter().enumerate().rev()`,
     calling `block.backward(&block_inputs[i], &d_x)`, updating `d_x` from
     `block_grad.d_input`, and pushing each `block_grad` onto a Vec. After the
     loop, reverse the Vec so `block_grads[i]` corresponds to `self.blocks[i]`.
  5. `Tensor::add_backward(&d_x)` → `(d_tok_out, d_pos_out)`.
  6. `self.token_emb.backward(token_ids, &d_tok_out)` and `self.pos_emb.backward(&positions, &d_pos_out)`.
  7. Assemble `GptGrads` and return.

- **`fixture_gpt_d4`** (`src/gpt.rs`, `#[cfg(test)]`) — the end-to-end fixture.
  `vocab=5, max_seq=4, d_model=4, heads=2, d_ff=8, layers=2`. Weights come from
  a deterministic `arb_vec(n, seed)` helper (`sin((i + seed) * 1.7) * 0.3`) so
  every parameter gets distinct values without typing out ~300 floats by hand.
  `d_model=4` is the smallest dim that avoids the layer-norm degeneracy
  discovered mid-stage (see below).

- **`gpt_backward_e2e_gradient_check`** (`src/gpt.rs`, `#[cfg(test)]`) — the
  capstone. Runs `model.forward → cross_entropy → cross_entropy_backward →
  Gpt::backward` once, then numerically verifies every one of the 29 parameter
  gradients (5 head + 12 per-block × 2 blocks) against the finite-difference
  gradient of the cross-entropy loss. Tolerance `5e-3`. A single test body with
  many compare blocks; the first failing assertion names the specific parameter
  and index.

## Build order

1. **Scaffold `GptGrads` (empty body) and `Gpt::backward` stub with step-by-step
   TODO comment and `todo!()` body.** User adds fields to `GptGrads` as tests
   demand, matching the pattern already established in Stage 10b's
   `TransformerBlockGrads`.

2. **`d_output_proj` (zero-layer fixture).** Simplest possible failing test.
   `Gpt::new(3, 4, 2, 1, 2, 0)` — zero transformer blocks means the only path
   through the model is `embed → add → final_norm → matmul(output_proj)`. Only
   requires step 1 of backward. Pass-through loss `sum(logits * d_logits)` lets
   us pretend any `d_logits` was the upstream gradient. First green.

3. **`d_final_norm_gamma`, `d_final_norm_beta` (zero-layer).** Both immediately
   derivable from the same `final_norm.backward` call. Small sibling tests; each
   forces `GptGrads` to grow one field.

4. **`d_token_emb_weight`, `d_pos_emb_weight` (zero-layer).** First tests
   exercising steps 4 (the `add_backward` split of `d_x`) and 5 (`Embedding::
   backward` scatter-accumulate). At zero layers, step 3 (the block loop) is a
   no-op, so this is clean.

5. **Tried: `d_token_emb_weight` on a 1-layer fixture** — intended to force step
   3. Green at tolerance `1e-2`. **Suspicious.** Pre-norm transformer blocks
   have residual identity paths that dominate the gradient; the "block's own
   contribution" to `d_token_emb` is small. Tightening tolerance to `1e-4`
   still green — even stranger.

6. **Pivoted: block-internal parameter test (`d_ff_w2`).** Accessed
   `grads.block_grads[0].d_ff_w2`. User pushed back: "don't contort the
   implementation for a test" — the test was prescribing both the struct shape
   (`block_grads: Vec<...>`) and the field name. Paused to reconcile:
   conceded that *some* representation of block grads has to exist; the
   `Vec<TransformerBlockGrads>` choice is natural (we already have
   `TransformerBlockGrads`) but the user owns the design.

7. **Added `block_grads.reverse()` discussion.** Built a 2-layer fixture with
   block-1 weights distinct from block-0, and an ordering test checking both
   `block_grads[0].d_ff_w2` and `block_grads[1].d_ff_w2` against their numerical
   counterparts. User commented out `block_grads.reverse()` — test still green.

8. **Scaled block 1 to 3× magnitude.** Hypothesis: reversed-ordering
   `block_grads[0]` would hold block 1's analytical (large) compared to block
   0's numerical (small) — mismatch unmistakable. Still green.

9. **Added a diagnostic `eprintln!` + sanity assert:** how different *are*
   `block_grads[0].d_ff_w2` and `block_grads[1].d_ff_w2`? Output:
   `max element-wise diff = 0.000000015` — both gradients were essentially
   **zero** (`~1e-8`, floating-point noise). That's why swapping them was
   invisible.

10. **Broke the symmetry by flipping to `token_ids = [2, 0]`** (chosen so the
    two embedding rows have *different* sign orderings of their elements —
    relevant because at `d_model=2`, layer norm's output is determined entirely
    by sign ordering). New diagnostic: d_ff_w2 now exactly **0.0** for both
    blocks. Worse, not better.

11. **Diagnosis: `d_model = 2` makes layer norm degenerate.** For a 2-element
    row `[a, b]`, the layer-norm output is exactly `[sign(a − b), -sign(a − b)]`
    — a discrete step function. ∂(norm_output)/∂(input) is zero almost
    everywhere, so `final_norm.backward`'s `d_input` is zero, `d_x` flowing into
    block 1 is zero, every downstream gradient is zero. Several earlier "green"
    tests were passing **vacuously**: both analytical and numerical saw zero.

12. **Pivoted to d_model=4 for the capstone.** Deleted the 2-layer fixture and
    test (structurally broken). Built `fixture_gpt_d4` with `arb_vec` helper to
    avoid typing out ~300 weights by hand. Wrote one monolithic
    `gpt_backward_e2e_gradient_check` test checking all 29 parameter gradients
    via real `cross_entropy` loss.

13. **Green on first run.** Backward is correct.

## Struggles and lessons

- **Residuals protect downstream gradients from step-3 bugs.** The 1-layer
  `d_token_emb_weight` test kept passing with a no-op step 3 because the block's
  input-gradient Jacobian is dominated by the identity path (residual skip). A
  buggy step 3 that just forwards `d_x` unchanged (skipping the block's own
  contribution) only misses the attn+ff Jacobians — small compared to identity.
  **Lesson:** if a model has skip connections, end-to-end tests on downstream
  parameters are insensitive to the transformed-path's correctness. Test the
  transformed-path parameters directly.

- **Prescribing struct shape via test access.** Wrote a test that accessed
  `grads.block_grads[0].d_ff_w2` before `GptGrads` had a `block_grads` field.
  Compile-failure forces user to add the field — which is a way of driving a
  structural decision by test-shape rather than design. User called this out:
  "don't contort the implementation for a test." Legitimate critique. The right
  framing is "some representation of block gradients must exist; a
  `Vec<TransformerBlockGrads>` is the natural choice, but that's a design
  decision you own." **Lesson:** failing tests should be red on *behavior*
  (wrong value), not on missing API surface, whenever possible.

- **Cascading layers of invisible bugs.** The block-ordering test was green
  with the reverse call commented out for a stack of different reasons as we
  iterated:
    1. With 1 block, `block_grads[0]` is the same entry whether reversed or not.
    2. With 2 blocks of *similar* weights, both analytical gradients have close
       values and fit within a `1e-2` tolerance window.
    3. With 2 blocks of 3× different weights, residual cross-coupling means the
       weaker block's upstream gradient is amplified by the stronger block's
       backward, flattening magnitudes.
    4. With asymmetric token IDs to break the layer-norm symmetry, the whole
       gradient collapsed to zero — revealing the actual root cause.
  **Lesson:** when a test keeps passing under conditions where it should fail,
  the coincidence is usually a series of near-cancellations, not one. Diagnostic
  prints of the actual values broke the loop — "it passes" tells you nothing;
  "here are the numbers" tells you everything.

- **`d_model = 2` is mathematically degenerate for LayerNorm.** The output of
  layer norm on a row lives on the unit sphere intersected with the "sum = 0"
  hyperplane — an `(N-2)`-dimensional manifold. For `N = 2`, that's
  zero-dimensional: two points, `[+1, -1]` and `[-1, +1]`. Layer norm is a sign
  function; its Jacobian w.r.t. input is zero almost everywhere. Any gradient
  test whose target is downstream of layer norm's backward is **vacuously**
  passing (both analytical and numerical see zero). This retroactively
  invalidates some earlier tests (`d_token_emb_weight`, `d_pos_emb_weight` at
  `d_model=2` were vacuous). Non-vacuous even at `d_model=2`: `d_output_proj`
  (pre-norm), `d_final_norm_gamma/beta` (layer norm's parameter gradients don't
  go through the input-Jacobian path). **Lesson:** picking `d_model=2` for
  "readable 2-element vectors" accidentally disabled half the test suite. Use
  `d_model ≥ 3` for any gradient-check fixture.

- **The diagnostic `eprintln!` that broke the logjam.** Three rounds of "still
  green, try more asymmetric weights" got us nowhere because we were reasoning
  about what *should* happen instead of looking at what *was* happening. Adding
  one `eprintln!` showing `block_grads[0].d_ff_w2 = [1e-8, -1e-8, 0, 0, 2e-8,
  -2e-8, 0, 0]` exposed the zero-gradient issue in 5 seconds. **Lesson:**
  diagnostic instrumentation is cheap and a closed-form answer when speculation
  gets you stuck.

## Discussions

- **The residual-identity phenomenon.** Every transformer with pre-norm +
  residuals has `block_output ≈ input + small_correction`. At initialization or
  with small learned weights, the identity component dominates, which is good
  for training stability (gradients flow). But it means downstream tests that
  pass gradients *through* a block can't distinguish "block backward is correct"
  from "block backward is approximately identity." Block-internal parameter
  gradients (which have no identity path to hide behind) are the sensitive
  targets for testing step 3.

- **Why `d_model = 2` is useless for training a transformer, mathematically.**
  Not a bug in our implementation — a consequence of LayerNorm's geometry.
  Normalizing a 2-vector to zero mean and unit variance leaves only two possible
  outputs (up to sign): `[+1, -1]` and `[-1, +1]`. Layer norm at `d_model=2`
  is effectively a sign detector; it can't represent *magnitudes* at all, and
  its gradient w.r.t. input is zero for any non-pathological input. No
  information about the input magnitude propagates past the first layer norm,
  so the model cannot learn from gradient signals. Real transformers use
  `d_model` in the hundreds or thousands (GPT-2 small: 768, GPT-3: 12288) —
  this degeneracy is purely an edge case for tiny teaching toys.

- **Per-block input caching during the forward replay.** A real ML framework
  records the forward computation graph and caches every intermediate. We're
  doing the extreme opposite: recomputing the forward inside `backward` each
  time. The one compromise for Stage 10c is the per-block-input cache: the
  straightforward replay `for block in &self.blocks { x = block.forward(&x); }`
  overwrites `x` each iteration, losing each block's input the moment the next
  iteration starts. Since block N's backward needs block N's *input* (not its
  output), we `push(x.clone())` *before* the `block.forward(&x)` call. Cheap at
  this scale; PyTorch's tape is this pattern applied to every operation, with
  gradient checkpointing as the escape hatch for huge models.

- **Test should drive behavior, not prescribe structure.** The instinct behind
  my initial block-grads-accessing test — "make the compile error force the
  field into being" — conflates two different reasons for test-failure:
  *behavioral* (wrong values) and *structural* (missing API). Structural
  failures are a bad driver because they commit the design to whatever the
  test happened to name first. Better: when a gradient fundamentally needs to
  land *somewhere*, explain the design choice and invite the user to shape it;
  then write a test against their chosen shape. In this project the user
  relented on the block_grads field (the vec was genuinely the natural choice)
  but made the underlying point well: "the test shouldn't be the design doc."

- **Pass-through loss vs actual cross-entropy in gradient tests.** Most of the
  Stage 10b tests used a pass-through loss `sum(y * d_output)` where `d_output`
  is an arbitrary frozen tensor. Its gradient w.r.t. any parameter equals
  `Gpt::backward`'s output given that same `d_output` as the upstream gradient
  — which cleanly separates "is the backward correct given this upstream
  gradient?" from "is the upstream gradient correct?" For Stage 10c's capstone
  we switched to real `cross_entropy` because the capstone is specifically the
  full pipeline including `cross_entropy_backward` as the upstream source.
  Both techniques are useful; they test different things.

- **Why one monolithic capstone test instead of 29 small tests.** Arguments for
  splitting: isolated failures, clearer names, easier to run one at a time.
  Arguments for one test: shared setup (forward + backward happen once, amortizing
  the expensive backward call across 29 checks), single place to see the full
  coverage, easier to add / remove checks. Went with monolithic because the test
  is the *capstone* — its job is "the whole system is correct," not "this
  specific gradient is correct." Panic messages include the parameter name and
  index, so localization is still fine.

- **Numerical gradient's `O(N)` cost meets the capstone's `29 × ~20 params ~ 500+
  perturbations` head-on.** Each parameter needs `2 × num_elements` forward
  passes, with the largest tensors (`ff.w1`, `ff.w2`) being 32 elements. Rough
  budget: ~1000 forward passes for the whole capstone, each on a tiny model →
  small fraction of a second. Numerical gradient is a testing-time tool, not a
  production tool; at this scale it's effectively free. In a real model with
  billions of parameters it would be completely infeasible — but we don't need
  it there, because once backprop is verified on a small model, it transfers
  exactly.

## File structure

```
src/
  lib.rs               — crate root (adds test_utils module under #[cfg(test)])
  tokenizer.rs         — the BPE tokenizer (stage 1)
  tensor.rs            — tensor type + backward primitives (stages 2, 8, 10a)
  embedding.rs         — embedding lookup + backward (stages 3, 10b)
  layer_norm.rs        — layer normalization + backward (stages 4, 10a)
  attention.rs         — causal mask, attention, MHA + all backwards (5, 10b)
  ffn.rs               — feed-forward network + FeedForward::backward
                         (stages 6, 10a primitives, 10b component)
  transformer_block.rs — transformer block + TransformerBlockGrads +
                         TransformerBlock::backward (stages 7, 10b)
  gpt.rs               — full GPT model + GptGrads + Gpt::backward
                         + end-to-end gradient check (stages 8, 10c)
  generate.rs          — sample() and generate() (stage 8)
  loss.rs              — cross_entropy, cross_entropy_backward (stage 9)
  training.rs          — make_training_pair and training integration (stage 9)
  test_utils.rs        — shared test utilities; numerical_gradient
  bin/
    bpe_playground.rs      — CLI playground for the tokenizer
    generate_playground.rs — CLI playground for end-to-end text generation
```
