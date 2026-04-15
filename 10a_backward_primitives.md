# Stage 10a: Backward Primitives

## What we built

The complete library of hand-derived backward functions for each tensor- and
layer-level operation. These are the reusable building blocks that Stage 10b's
component backwards (`FeedForward::backward`, `MultiHeadAttention::backward`,
etc.) will compose, and that Stage 10c's full-model backward will ultimately
invoke end-to-end. Every primitive is verified against either a hand-computed
test vector or a numerical gradient check, so by the end of the stage we have
firm ground to stand on for the larger backwards coming next.

- **`Tensor::matmul_backward`** (`src/tensor.rs`) — given `Y = A @ B` and
  `dL/dY`, returns `(dL/dA, dL/dB) = (dL/dY @ B^T, A^T @ dL/dY)`. Committed at
  the start of the stage as a freebie carried over from Stage 9's loose ends.

- **`Tensor::relu_backward`** (`src/ffn.rs`) — given `input` and `dL/dy`, returns
  `dL/dx` where each position is `dL/dy` if `input > 0`, zero otherwise. The
  simplest real backward in the project, establishing the canonical signature
  pattern: **(forward inputs, upstream gradient) → downstream gradient(s)**.

- **`Tensor::add_backward`** (`src/tensor.rs`) — given `dL/dy` for `y = a + b`,
  returns `(dL/da, dL/db)`, each a clone of `dL/dy`. Degenerate mathematically,
  but teaches the "branch in forward → two gradient paths in backward" idea that
  underpins residual connections.

- **`Tensor::scale_backward`** (`src/tensor.rs`) — given `dL/dy` for `y = α · x`
  with scalar `α`, returns `dL/dx = α · dL/dy`. One-liner: `d_output.scale(α)`.
  Only one gradient is returned because `α` is a plain `f32` constant, not a
  learnable tensor parameter.

- **`Tensor::softmax_backward`** (`src/tensor.rs`) — given the softmax *output*
  `s = softmax(x)` and `dL/ds`, returns `dL/dx`. Per row: compute the scalar
  `c = dot(dL/ds, s)`, then output `s_j · (dL/ds_j − c)` element-wise. The full
  `N × N` Jacobian never needs to be constructed — the Jacobian-vector product
  collapses into an `O(N)` pass per row.

- **`Tensor::transpose_backward`** (`src/tensor.rs`) — given `dL/dY` for
  `Y = X^T`, returns `dL/dX = (dL/dY)^T`. The backward of a pure rearrangement
  is the forward applied in reverse.

- **`Tensor::add_bias_backward`** (`src/ffn.rs`) — given `dL/dout` for
  `out[i, j] = X[i, j] + b[j]`, returns `(dL/dX, dL/db)` where `dL/dX = dL/dout`
  and `dL/db` is `dL/dout` summed column-wise. First appearance of the
  broadcasting-in-backward-is-a-sum rule: the bias was reused across every row,
  so its gradient sums contributions from every row.

- **`Tensor::slice_cols_backward`** (`src/tensor.rs`) — given `dL/dY` for
  `Y = X.slice_cols(start, end)`, returns `dL/dX` of the original width with the
  upstream gradient placed at columns `start..end` and zeros everywhere else.

- **`Tensor::concat_cols_backward`** (`src/tensor.rs`) — inverse of
  `slice_cols_backward`. Given `dL/dout` and the column widths of the original
  inputs, returns a `Vec<Tensor>` — one gradient per original input — by
  slicing the upstream gradient back apart. Reuses `slice_cols` directly.

- **`LayerNorm::backward`** (`src/layer_norm.rs`) — the biggest of the
  primitives. Returns `(dL/dx, dL/dγ, dL/dβ)`. The γ and β gradients are
  trivial column-wise sums (β is plain sum; γ is sum of `dL/dy · x̂`). The `x`
  gradient is the scary one — every output element in a row depends on every
  input element three ways (directly, via `μ`, via `σ²`), and the closed form
  has three terms per position involving two per-row mean corrections.
  Numerically verified.

- **`test_utils::numerical_gradient`** (`src/test_utils.rs`) — lifted out of
  `src/loss.rs` (where it was a private test helper from Stage 9) and promoted
  to a shared `#[cfg(test)] pub mod test_utils` module. Both `loss.rs` and
  `layer_norm.rs` now use it. The single most important tool in this stage —
  without it, `LayerNorm::backward` would have been unverifiable.

## Build order

1. **`matmul_backward` — already done.** Written at the tail of Stage 9 but
   uncommitted; included here for completeness. Derived by Jacobian algebra
   that collapses to `(dL/dY @ B^T, A^T @ dL/dY)`. Hand-computed 1×2 · 2×1 test
   case.

2. **`relu_backward`.** Smallest real backward. Element-wise local derivative,
   mix of negative/zero/positive inputs to verify the `x > 0` convention at the
   boundary. Established the canonical signature and test shape.

3. **`add_backward`.** Two-line backward returning `(d_output.clone(),
   d_output.clone())`. Discussed the "branch in forward = sum in backward" rule
   that motivates having it as a named primitive instead of inlining two
   clones.

4. **`scale_backward`.** One-liner reusing the forward: `d_output.scale(α)`.
   Pattern recognition for "backward is forward applied to `d_output` when the
   local derivative is a constant factor."

5. **`softmax_backward`.** First mathematically non-trivial backward. Walked
   through the Jacobian derivation, then the symbolic collapse that reduces the
   `N × N` matrix to a scalar-plus-elementwise-pass. Two-row test with
   hand-computed exact values (chosen so results are exact f32 representations
   — no floating-point tolerance needed).

6. **`transpose_backward`.** One-liner: `d_output.transpose()`. Established
   the "pure rearrangement → backward is forward in reverse" rule.

7. **`add_bias_backward`.** First broadcasting backward. Introduced the rule
   that broadcasting across an axis in forward means summing over that axis in
   backward.

8. **`slice_cols_backward` and `concat_cols_backward`.** Done as a pair. Slice's
   backward is a zero-padded placement; concat's backward is a list of slices.
   These are shape-shuffling plumbing but they'll be heavily used in attention's
   head split/concat.

9. **Lifted `numerical_gradient` to a shared module.** Before tackling layer
   norm, moved Stage 9's private helper from `loss.rs` into a new
   `src/test_utils.rs`, renamed its argument `logits` → `x`, and added
   `#[cfg(test)] pub mod test_utils` to `lib.rs`. Updated `loss.rs`'s existing
   test to use the shared version.

10. **`LayerNorm::backward`.** Structured as four steps inside one function:
    (a) recompute `x̂` and per-row `stddev` from `input`, (b) `d_beta`
    column-wise sum, (c) `d_gamma` column-wise sum of `d_output · x̂`, (d)
    `d_input` via the full closed-form expression. Three separate tests, one
    per returned gradient, each pinning down its piece against either exact
    values (`d_beta`) or the numerical gradient (`d_gamma`, `d_input`).

## Struggles and lessons

- **The `add_bias_backward` square-matrix coincidence.** First implementation
  had the data-write indices and the `d_output.get` indices swapped
  (`data[row_idx] += d_output.get(&[col_idx, row_idx])`), but the test passed
  because the test matrix was 3×3. A non-square matrix would either panic
  (out-of-bounds on the read) or produce wrong sums. Caught the bug only
  through tracing the code *after* believing it worked. **Lesson:** when an
  operation reduces along one of two axes, test it on a non-square matrix. The
  shape asymmetry is what exposes axis bugs.

- **The `slice_cols_backward` flat-index bug.** First implementation computed
  flat index as `row_idx * num_cols + col_idx`, where `num_cols` was pulled
  from `d_output` (the narrow one) instead of from `original_cols` (the wide
  one). Row 0 wrote to the right places, but subsequent rows wrote into the
  wrong row of the output. The correct fix was `row_idx * original_cols +
  col_idx`. **Lesson:** when writing into a tensor of one shape based on data
  read from a tensor of another shape, the indexing arithmetic has to use the
  *destination's* stride, not the source's.

- **Misread of the `d_gamma` formula as "sum first, then multiply".** The
  formula `Σ_rows d_output[row, i] · x̂[row, i]` has the multiplication *inside*
  the sum. A natural (but wrong) first read is "column-sum `d_output`, then
  multiply by `x̂`." Resolving this required spelling out, with concrete
  2×3-shaped example matrices, that the multiplication happens elementwise at
  every `(row, col)` position *before* the summation collapses rows.
  **Lesson:** when a formula has both a summation and a product, the order of
  operations is always "multiply first (elementwise), then sum" — because you
  can't pull a per-position product outside a summation.

- **Thinking `forward()` could be called to get `x̂`.** Natural question: the
  forward already computes `x̂` as its `norm` local; can we just call
  `ln.forward(input)` and use the result? No — `forward` returns
  `y = γ · x̂ + β`, not `x̂`. They coincide only when γ=1 and β=0. Since the
  backward tests deliberately use non-trivial γ and β, this shortcut would
  produce a silently-wrong `x_hat`. Two valid resolutions: (1) inline the
  mean/variance/normalize math at the top of `backward`, or (2) refactor a
  `normalize` helper that both `forward` and `backward` call. Went with (1) to
  avoid churning working code.

- **Misreading x̂ as a per-row summary.** At one point thought x̂ was a 1D tensor
  with "the average of every row of the input" — i.e. confused it with μ. In
  fact x̂ is the same shape as `input` (2D `[M, N]`): every element is
  normalized to zero-mean and unit-variance *within its row*. μ and σ² are the
  per-row scalars; x̂ is the whole normalized tensor.

- **The `d_input` variable-swap bug.** The last line of the inner loop had
  `rest = d_x_hat_i − mean_d_x_hat − d_x_hat_i * mean_d_x_hat_x_hat`, but the
  closed form calls for `x̂_i · mean_dxhat_xhat` in the third term, not
  `dx̂_i · mean_dxhat_xhat`. Caught by the numerical gradient check — this is
  exactly the kind of transcription error that numerical checking is for. The
  analytical gradient was off by a consistent amount at every position, which
  the numerical gradient exposed within tolerance.

- **The agent's false-positive bug report on `stddevs`.** While diagnosing the
  `d_input` bug, the agent flagged the `stddevs` construction as wrong
  (claiming it was length M×N when it "should" be length M). In fact the
  existing code pushed `stddev` once per `(row, col)` pair, producing an M×N
  vector where every column of a given row held the same value — the 2D-style
  indexing `stddevs[row_idx * num_cols + col_idx]` downstream then pulled the
  right number. It was wasteful but correct. The agent retracted. **Lesson:**
  "inefficient" and "wrong" are different categories, and it's worth asking
  "does this actually produce the wrong answer, or just produce the right
  answer the slow way?" before fixing anything.

## Discussions

- **Why backward signatures differ.** Spent time early in the stage on the
  question of why some backwards return a single tensor and others return
  tuples. The underlying rule is simple: **a backward returns one gradient per
  differentiable input of the forward op.** ReLU takes one input, so returns
  one gradient. Matmul takes two, so returns two. LayerNorm takes three (`x`,
  `γ`, `β`), so returns three. A second independent axis of variation is
  whether the backward needs the original forward inputs as arguments —
  `add_backward` doesn't (local derivative is 1, no input dependence),
  `relu_backward` needs `input` (to check sign), `matmul_backward` needs both
  `A` and `B`, `softmax_backward` needs the softmax *output* (because the
  collapsed formula references `s`, not `x`). These two axes are governed by
  the forward op's math, not by stylistic consistency.

- **The "branch in forward = sum in backward" rule.** The fundamental rule of
  reverse-mode autodiff: when a tensor is used in multiple places in the
  forward pass, its gradient is the *sum* of the contributions along each
  path. `add_backward` is the canonical primitive for this — it splits the
  upstream gradient into two identical copies, one per operand. When those
  operands are the same tensor (as in a residual connection `y = x + f(x)`),
  the caller sums the two identical gradients. Broadcasting is a special case
  of the same rule: a bias reused across M rows contributes to M outputs, so
  its gradient is M row-wise contributions summed together. This rule will
  appear three more times in Stage 10b — inside `add_bias_backward` (already
  used), inside `TransformerBlock::backward` for the residual paths, and
  inside `Embedding::backward` where repeated token IDs sum into the same row
  of the embedding table.

- **The softmax Jacobian collapse.** Softmax has a dense `N × N` Jacobian per
  row because the normalizer in the denominator couples every output to every
  input. The naive backward would materialize that Jacobian and compute a
  full matrix-vector product — `O(N²)` memory and time per row. Instead, the
  closed form collapses to: compute one scalar `c = Σ dL/ds · s`, then
  produce each output element as `s_j · (dL/ds_j − c)`. `O(N)` memory and
  time, no Jacobian ever instantiated. The collapse is symbolic, not
  computational — it falls out of distributing the Jacobian into its
  diagonal and outer-product pieces and recognizing what the resulting
  summation means. This is the "derive the ugly form, collapse symbolically,
  implement only the collapsed version" methodology that the rest of the
  stage (and the rest of Stage 10) relies on.

- **LayerNorm's geometric invariants.** LayerNorm produces a row that's
  invariant to two transformations of the input: adding a constant to every
  element of the row (shift-invariance, absorbed by μ), and scaling every
  element by a constant (scale-invariance, absorbed by σ²). The backward
  reflects that: the two `(1/N) · Σ …` correction terms in the closed form are
  *projections* that remove any component of the upstream gradient pointing
  along those two invariant directions. A gradient pointing purely along
  "shift everything uniformly" has no effect on the output, so its
  downstream-gradient contribution must be zero — and the mean-subtraction
  term enforces that. Similarly for the "scale everything proportionally"
  direction and the `x̂_i · (1/N) · Σ (dx̂_k · x̂_k)` term. The algebra is messy
  but the geometry is clean: "LayerNorm's forward kills two directions in its
  input; LayerNorm's backward projects those same two directions out of the
  gradient."

- **Why `softmax_backward` takes the output, not the input.** The collapsed
  formula is expressed entirely in terms of `s = softmax(x)`, not `x` itself.
  Taking `s` as the argument matches the math directly and, practically, the
  caller already has `s` from the forward pass — there's no cost to using it.
  This "express the backward in terms of whatever quantity it naturally
  references" principle will recur: `LayerNorm::backward` needs `x̂` and
  `stddev`, `Embedding::backward` needs the token IDs, etc.

- **Numerical gradient checking as a tool, not a test.** The numerical
  gradient's role is to independently validate a hand-derived analytical
  gradient, not to replace it. At runtime, analytical backwards are `O(1)`
  forward-pass-worth of work per gradient; numerical gradients are `O(N)`
  forward passes where `N` is the input size. For a real model, numerical
  gradient is unusable at scale — but as a testing tool, it's unbeatable. It
  uses *only* the forward function, so any disagreement between it and the
  analytical backward is definitively a bug in the backward. This tool
  single-handedly made `LayerNorm::backward` tractable: the closed form has
  three terms with two per-row scalar corrections and is a transcription
  minefield, but with numerical checking any transcription error surfaces
  within seconds as a diff at specific positions.

- **Two tricks for testing backwards without hand-computing them.** The
  numerical-gradient pattern from the `d_gamma` and `d_input` tests is worth
  noticing. For `d_gamma`: construct a scalar loss `L(γ) = Σ d_output ·
  forward(input; γ)`. Then `∂L/∂γ` (computed numerically) equals the
  `d_gamma` that `backward` should produce. Why? Because if we *pretend* the
  upstream gradient is `d_output` (a frozen tensor), the chain rule says
  `∂L/∂γ = Σ d_output · ∂y/∂γ`, which is exactly what `d_gamma` computes.
  Same trick works for `d_input` (perturb `input`, hold γ/β fixed), `d_beta`
  (perturb β), or any other learned parameter. This pattern generalizes to
  every component backward in Stage 10b.

- **Notation conventions.** `·` is plain scalar or elementwise multiplication
  depending on context; `@` is matrix multiplication (Python/NumPy
  convention). A letter with a hat (like `x̂`) is a transformed or normalized
  version of the base variable — for LayerNorm specifically, `x̂` is the
  mean-subtracted, variance-normalized input. Greek letters `γ`, `β` are the
  learned scale and shift in LayerNorm, standard across the ML literature.

## File structure

```
src/
  lib.rs               — crate root (adds test_utils module under #[cfg(test)])
  tokenizer.rs         — the BPE tokenizer (stage 1)
  tensor.rs            — tensor type + matmul/add/scale/softmax/transpose/
                         slice_cols/concat_cols backwards (stages 2, 8, 10a)
  embedding.rs         — embedding lookup table (stage 3)
  layer_norm.rs        — layer normalization + backward (stages 4, 10a)
  attention.rs         — causal mask and multi-head attention (stage 5)
  ffn.rs               — feed-forward network + relu/add_bias backwards
                         (stages 6, 10a)
  transformer_block.rs — transformer block with residual connections (stage 7)
  gpt.rs               — full GPT model and forward pass (stage 8)
  generate.rs          — sample() and generate() (stage 8)
  loss.rs              — cross_entropy, cross_entropy_backward (stage 9)
  training.rs          — make_training_pair and training integration (stage 9)
  test_utils.rs        — shared test utilities; contains numerical_gradient
                         (moved from loss.rs in stage 10a)
  bin/
    bpe_playground.rs      — CLI playground for the tokenizer
    generate_playground.rs — CLI playground for end-to-end text generation
```
