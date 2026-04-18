# Stage 10b: Component Backward Functions

## What we built

Backward methods on each model component, composing Stage 10a's primitives into
complete reverse passes that mirror each component's `forward` method. Every backward
was driven by numerical-gradient tests that independently verify correctness using
only the forward function. By the end of this stage, every component can produce
gradients for all its learnable parameters given an upstream gradient — the last
prerequisite before wiring them together into a full-model backward in Stage 10c.

- **`FeedForward::backward`** (`src/ffn.rs`) — given `input` and `d_output`, walks
  the FFN forward in reverse: `add_bias_backward` → `matmul_backward` →
  `relu_backward` → `add_bias_backward` → `matmul_backward`. Returns
  `(d_input, d_w1, d_b1, d_w2, d_b2)`. Recomputes `pre_act` and `act` from
  `input` + weights at the top of backward — the first instance of the "replay
  forward to get intermediates" pattern that recurs in every component backward.

- **`causal_mask_backward`** (`src/attention.rs`) — zeroes the above-diagonal
  entries of `d_output`, passes the rest through. Same structure as `causal_mask`
  itself, just with `0.0` instead of `-infinity` — refactored into a shared
  `apply_causal_mask(input, val)` helper that both forward and backward call.

- **`attention_scores_backward`** (`src/attention.rs`) — undoes `(q @ k^T) / √d_k`.
  Two stages: `scale_backward` (with the same `1/√d_k` scalar as forward, not its
  inverse), then `matmul_backward(q, k.transpose(), ...)` to get `(d_q, d_kt)`,
  then `transpose_backward(d_kt)` → `d_k`. Clean three-liner that mirrors forward
  mechanically.

- **`attention_backward`** (`src/attention.rs`) — full single-head attention
  backward. Recomputes `weights = softmax(causal_mask(attention_scores(q, k)))`,
  then walks backward: `matmul_backward` (undo `@ v`) → `softmax_backward` →
  `causal_mask_backward` → `attention_scores_backward`. Returns `(d_q, d_k, d_v)`.

- **`MultiHeadAttention::backward`** (`src/attention.rs`) — the biggest backward in
  the project. Replays the full forward (three Q/K/V projections, per-head slicing,
  attention, concat), then reverses: `matmul_backward` (undo `concat @ W_o`) →
  `concat_cols_backward` (split gradient into per-head pieces) → per-head loop
  calling `attention_backward` → `concat_cols` to reassemble per-head `d_q`/`d_k`/
  `d_v` into full-width gradients → three `matmul_backward` calls for the Q/K/V
  projections → sum three `d_input` contributions. Returns
  `(d_input, d_w_q, d_w_k, d_w_v, d_w_o)`.

- **`TransformerBlock::backward`** (`src/transformer_block.rs`) — handles two
  residual connections. Returns a `TransformerBlockGrads` struct with 13 fields
  (`d_input` + 12 parameter gradients). At each residual: `add_backward` clones the
  upstream gradient to both the skip path and the sub-layer path; downstream, the
  two contributions sum back together. Steps: undo residual 2 → `ff.backward` →
  `norm2.backward` → sum skip + norm2 paths → undo residual 1 →
  `self_attn.backward` → `norm1.backward` → sum skip + norm1 paths.

- **`Embedding::backward`** (`src/embedding.rs`) — conceptually different from every
  other backward because forward was an index lookup, not a matmul. No `d_input`
  (token IDs are integers, not differentiable). Returns `d_weight` with the same
  shape as the embedding table: for each sequence position, the upstream gradient
  for that position accumulates (`+=`) into the row corresponding to that position's
  token ID. If the same token ID appears at multiple positions, its row receives the
  sum of all their gradients.

## Build order

1. **`FeedForward::backward` — d_input test.** First component backward, simplest
   forward to reverse. Scaffolded the stub with a step-by-step TODO comment.
   Struggled with which tensors to pass as `a` and `b` in `matmul_backward` — the
   rule is: pass the same tensors that were the left and right operands of the
   original `matmul` call. Also needed to recompute `pre_act` and `act` inside
   backward, establishing the recompute pattern.

2. **FFN parameter gradient tests.** Added `d_w2`, `d_b2`, `d_w1`, `d_b1` tests
   one at a time. Each perturbs one parameter while holding everything else fixed.
   All passed immediately against the already-complete implementation.

3. **`causal_mask_backward`.** Trivial one-liner: zero above-diagonal, pass rest
   through. Refactored forward's `causal_mask` to share a helper
   `apply_causal_mask(input, val)` with backward, differing only in the sentinel
   value (`-inf` vs `0.0`).

4. **`attention_scores_backward`.** Two bugs on the way: (a) passed `√d_k` to
   `scale_backward` instead of `1/√d_k` — backward needs the *same* scalar as
   forward, not its inverse; (b) passed `k` to `matmul_backward` instead of
   `k.transpose()` — must match what forward actually multiplied by.

5. **`attention_backward`.** Composes four backward calls for one head. Main
   stumbling point: `softmax_backward(softmax_output, d_output)` — argument order
   matters, and the upstream gradient flowing in is `d_weights` (from the
   `matmul_backward` of `weights @ v`), not the attention op's overall `d_output`.
   Two rounds of swapped arguments before landing on the right call.

6. **`MultiHeadAttention::backward` — d_input test.** The hardest backward. Key
   decisions: (a) replay the full forward at the top to get `q`, `k`, `v`, and
   `concat`; (b) re-slice Q/K/V per head inside the backward loop rather than
   caching them from the forward replay; (c) collect per-head `d_h_q`/`d_h_k`/
   `d_h_v` into `Vec`s, then `concat_cols` them back to full width — recognizing
   that `concat_cols` is the natural reverse of `slice_cols` when the slices are
   contiguous; (d) sum three `d_input` contributions from the three Q/K/V
   projection matmuls. A Rust range bug (`num_heads-1..0` is empty — Rust ranges
   are ascending only) was caught before it caused a test failure.

7. **MHA parameter gradient tests.** Four more tests (`d_w_q`, `d_w_k`, `d_w_v`,
   `d_w_o`) — all passed immediately.

8. **`TransformerBlock::backward`.** Introduced `TransformerBlockGrads` struct to
   hold 13 gradient fields (too many for a tuple). Two residual splits and sums.
   Main bug: step 8's `d_input` sum initially used `d_x1_from_norm2` (the norm2
   path's contribution to x1, consumed in step 4) instead of `d_input_from_norm1`
   (the norm1 path's contribution to input, from step 7). This passed anyway due
   to loose tolerance on small tensors — a reminder that `1e-2` tolerance on
   d_model=2 can mask bugs.

9. **`Embedding::backward`.** Different flavor: no chain rule, no matmul, just
   accumulating upstream gradient rows into the embedding table keyed by token ID.
   Main bug: initially indexed into `d_weight` by `tok_idx` (sequence position)
   instead of `token_id` (which row of the weight table to target). Test uses
   duplicate token IDs (`[2, 0, 2]`) to exercise the accumulation case.

## Struggles and lessons

- **`matmul_backward`'s `a` and `b` arguments.** The most common bug across the
  entire stage: passing the wrong tensor as `a` or `b` to `matmul_backward`. The
  rule is mechanical — pass the same tensors that were the left and right operands
  of the forward `matmul` — but in practice, the backward context is full of
  intermediate gradients with similar-sounding names, and it's easy to grab the
  wrong one. This happened in FFN backward (passed a gradient as `a`), in
  attention_scores_backward (passed `k` instead of `k.transpose()`), and in MHA
  backward (swapped `b` and `d_output` slots). **Lesson:** before calling
  `matmul_backward`, find the exact forward `matmul` call it undoes and
  copy-paste the operands.

- **`softmax_backward`'s argument order.** `softmax_backward(softmax_output,
  d_output)` takes the softmax *output* first and the upstream gradient second.
  Inside `attention_backward`, two things with the word "output" float around:
  `weights` (the softmax output) and `d_output` (the attention op's upstream
  gradient). The softmax's upstream gradient is `d_weights` (from the matmul
  backward of `weights @ v`), not `d_output`. Got the arguments wrong twice
  before landing on `softmax_backward(&weights, &d_weights)`.

- **Residual gradient accumulation appears simple but is easy to misroute.**
  `add_backward` returns two clones of `d_output`, and the two paths eventually
  rejoin as a sum. The tricky part isn't the math — it's bookkeeping which
  `d_input` came from which path when multiple residuals cascade. In
  `TransformerBlock::backward`, the step-8 sum initially used a gradient from
  step 3 (already consumed) instead of from step 7, and the test passed anyway
  because `d_model=2` with `1e-2` tolerance didn't discriminate. **Lesson:**
  variable naming discipline (descriptive suffixes like `_from_norm1`,
  `_from_norm2`) pays off in multi-residual code, and tight tolerances catch more
  bugs than loose ones.

- **Recomputing forward intermediates.** Every component backward needs values
  from the forward pass that the backward function doesn't receive as arguments
  (FFN needs `pre_act` and `act`; attention needs `weights`; MHA needs `q`, `k`,
  `v`, `concat` and per-head slices; transformer block needs `norm1_out`,
  `attn_out`, `x1`, `norm2_out`). In this project, the backward simply
  recomputes them at the top. Production frameworks cache them during forward
  ("the tape") to avoid redundant work, with an opt-in escape hatch (gradient/
  activation checkpointing) that deliberately recomputes to save memory on huge
  models.

- **`concat_cols` as the reverse of `slice_cols`.**  After `slice_cols` splits a
  tensor into per-head chunks, `concat_cols` reassembles them — and this works
  in both directions. Forward: slice Q into per-head h_q chunks, run attention,
  concat the outputs. Backward: `concat_cols_backward` splits d_concat into
  per-head d_h_out chunks, run attention_backward, `concat_cols` reassembles
  per-head d_h_q chunks back into d_q. The symmetry is satisfying and meant that
  `slice_cols_backward` (the zero-padded version) was never needed in MHA — just
  `concat_cols` in both directions.

- **Embedding backward is a different species.** Every other backward composes
  chain-rule primitives. Embedding backward is a scatter-accumulate: loop over
  sequence positions, index by token ID (not position index), `+=` into the
  target row. The "same sum-over-uses rule" from `add_bias_backward` applies —
  a token used at multiple positions contributes gradient from each — but the
  mechanism is a loop with `+=`, not a linear-algebra operation.

## Discussions

- **Production frameworks cache forward intermediates ("the tape").** When PyTorch
  or JAX runs a forward pass, it records a computation graph and stashes the
  intermediate activations that each backward op will need. This avoids the
  redundant recomputation we do in our backward functions. The trade-off is
  memory: for a large model, storing every intermediate activation for every layer
  can blow GPU memory. Gradient checkpointing (also called activation
  checkpointing) is the middle ground — discard some intermediates and recompute
  them during backward, trading compute for memory. Our toy does the extreme
  version (recompute everything, cache nothing), which is fine at this scale.

- **Why head order doesn't matter in the backward loop.** The per-head attention
  backward calls are independent — each head's gradient depends only on its own
  q/k/v slice and its own d_h_out, not on any other head's gradient. So the loop
  can run in any order (forward, reverse, or parallel). This is unlike the
  sequential forward steps (norm → attention → residual → norm → FFN → residual),
  where each step's output feeds the next and the backward must reverse that order.
  The general rule: **reverse the order of sequential dependencies; iterate
  independent work in any order.**

- **The `TransformerBlockGrads` struct foreshadows the model-level gradient
  structure.** Returning 13 gradients in a tuple would be unreadable, so a named
  struct was introduced. In Stage 10c, `Gpt::backward` will need to aggregate
  gradients from multiple transformer blocks plus embeddings plus a final layer
  norm — the struct approach scales to that naturally, either by nesting
  `TransformerBlockGrads` inside a `GptGrads` struct or by flattening into a
  parallel weight structure.

- **The scatter-accumulate pattern in `Embedding::backward`.** Forward is a
  *gather* (read rows from the table by index), backward is a *scatter* (write
  gradient rows back into the table by index, accumulating with `+=`). This
  gather/scatter duality is universal in ML: any operation that selects or indexes
  into a parameter has a backward that accumulates into the same locations. The
  `+=` handles duplicates: if token 42 appears at positions 3, 7, and 11, its
  embedding gradient is the sum of d_output rows 3, 7, and 11. This is the same
  "used in multiple places → sum the contributions" rule from `add_bias_backward`,
  just with irregular indexing instead of broadcasting.

## File structure

```
src/
  lib.rs               — crate root (adds test_utils module under #[cfg(test)])
  tokenizer.rs         — the BPE tokenizer (stage 1)
  tensor.rs            — tensor type + backward primitives (stages 2, 8, 10a)
  embedding.rs         — embedding lookup + backward (stages 3, 10b)
  layer_norm.rs        — layer normalization + backward (stages 4, 10a)
  attention.rs         — causal mask, attention_scores, attention, MHA +
                         all backwards: causal_mask_backward,
                         attention_scores_backward, attention_backward,
                         MultiHeadAttention::backward (stages 5, 10b)
  ffn.rs               — feed-forward network + FeedForward::backward
                         (stages 6, 10a primitives, 10b component)
  transformer_block.rs — transformer block + TransformerBlockGrads +
                         TransformerBlock::backward (stages 7, 10b)
  gpt.rs               — full GPT model and forward pass (stage 8)
  generate.rs          — sample() and generate() (stage 8)
  loss.rs              — cross_entropy, cross_entropy_backward (stage 9)
  training.rs          — make_training_pair and training integration (stage 9)
  test_utils.rs        — shared test utilities; numerical_gradient
  bin/
    bpe_playground.rs      — CLI playground for the tokenizer
    generate_playground.rs — CLI playground for end-to-end text generation
```
