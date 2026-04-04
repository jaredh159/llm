# Stage 5: Multi-Head Self-Attention

## What we built

The core mechanism of the transformer — multi-head self-attention — in
`src/attention.rs`. This is how each token decides which other tokens are
relevant to it and pulls in their information. The module consists of:

- **softmax()** — converts a row of arbitrary numbers into a probability
  distribution (positive, sums to 1). Uses the numerical stability trick of
  subtracting the row max before exponentiating to prevent `f32` overflow.
  Operates row-wise on 2D tensors.

- **attention_scores()** — computes `(Q × K^T) / √d_k`. Takes query and key
  tensors `[seq_len, d_k]`, returns `[seq_len, seq_len]` — a score for every
  token pair. The scaling by `1/√d_k` keeps dot products from growing too large
  before softmax.

- **causal_mask()** — sets all scores above the diagonal to negative infinity.
  This prevents each token from attending to future tokens, which is required
  for autoregressive (left-to-right) language models. Softmax turns negative
  infinity into zero weight.

- **attention()** — single-head attention: `softmax(causal_mask(scores)) × V`.
  Combines scoring, masking, and value weighting in one call.

- **MultiHeadAttention struct** — holds four learned weight matrices (`w_q`,
  `w_k`, `w_v`, `w_o`) each of shape `[d_model, d_model]`, plus `num_heads`.
  The three projection matrices are conceptually `num_heads` separate smaller
  matrices packed side-by-side for computational efficiency.

- **MultiHeadAttention::forward()** — the full pipeline:
  1. Project input into Q, K, V via matmul with weight matrices
  2. Split each into per-head chunks via `slice_cols`
  3. Run single-head attention on each head independently
  4. Concatenate head outputs via `concat_cols`
  5. Multiply by W_O to combine heads back into `[seq_len, d_model]`

## Build order

1. **softmax — single row** — implemented the three-step algorithm:
   exponentiate each value, sum the results, divide each by the sum. First test
   verified output probabilities and sum-to-1 property.

2. **softmax — multiple rows** — verified row independence: each row gets its
   own probability distribution. Equal inputs produce uniform distribution (1/3
   each).

3. **softmax — numerical stability** — naive `e^x` overflows for large inputs.
   Fix: subtract the row's maximum before exponentiating. Mathematically
   equivalent (the max cancels in numerator and denominator), but keeps values
   in a safe range.

4. **attention_scores** — `Q × K^T / √d_k`. A one-liner using existing
   `matmul`, `transpose`, and `scale` methods.

5. **causal_mask** — iterate over the score matrix, set positions where
   `col > row` to `f32::NEG_INFINITY`.

6. **attention — single-head with causal masking** — wired `attention_scores`,
   `causal_mask`, `softmax`, and a final matmul with V together. Test verified
   that token 0 can only see itself, token 1 averages tokens 0–1, etc.

7. **Tensor::slice_cols** — extract a column range from a 2D tensor. Needed to
   split projected Q/K/V into per-head chunks.

8. **Tensor::concat_cols** — concatenate multiple 2D tensors along the column
   axis. Needed to reassemble head outputs.

9. **MultiHeadAttention::new** — struct with four `[d_model, d_model]` weight
   matrices initialized to zeros, plus `num_heads`. Asserts `d_model` is
   divisible by `num_heads`.

10. **MultiHeadAttention::forward** — the full 5-step pipeline. Tested with
    identity weight matrices so projections are pass-through and the result is
    traceable by hand.

## Tensor additions

- **dim()** — returns the size of a given dimension. Cleaner than
  `shape()[i]` and used throughout attention code.
- **rows()** — iterator over row slices of a 2D tensor using `chunks()`.
  Eliminated repeated manual index arithmetic in softmax and layer norm.
- **slice_cols()** — extract a contiguous column range from a 2D tensor.
- **concat_cols()** — stitch multiple 2D tensors side-by-side along columns.
- **Display impl** — PyTorch-style formatting for debugging: right-aligned
  values with 3 decimal places, labeled with shape.

## Struggles and lessons

- **f32 doesn't impl Ord** — can't use `.max()` on an iterator of floats
  because `NaN` breaks total ordering. Used
  `fold(f32::NEG_INFINITY, f32::max)` instead.

- **Passing the wrong tensor** — first `attention()` implementation passed `v`
  to `attention_scores` instead of `k`. Tests passed with the specific test
  values by coincidence. A reminder that passing tests don't prove correctness —
  the types were the same so the compiler couldn't catch it.

- **Causal mask broke the pre-mask test** — adding `causal_mask` into
  `attention()` broke the earlier test that expected token 0 to attend to
  future tokens. Removed the stale test since `test_causal_attention` covers
  the correct behavior.

## Discussions

- **What is softmax?** — converts any vector of real numbers into a
  probability distribution. Exponentiates each value, then normalizes by the
  sum. Unlike linear normalization (dividing by the sum), softmax amplifies
  differences — the largest value gets a disproportionately large share. Also
  handles negative inputs gracefully since `e^x` is always positive.

- **Why e (Euler's number)?** — `e ≈ 2.71828`, the natural growth constant
  discovered by Bernoulli in the 1600s and characterized by Euler in the
  1700s. Any exponential base would amplify differences, but `e` has the
  unique property that its derivative is itself, making backpropagation
  calculus clean. The name "softmax" comes from it being a smooth
  approximation of argmax — most weight on the winner, but not all.

- **The attention formula** — `Attention(Q, K, V) = softmax(Q·K^T / √d_k) · V`,
  from the 2017 "Attention Is All You Need" paper. Q (query) = "what am I
  looking for?", K (key) = "what do I contain?", V (value) = "what do I give
  to whoever attends to me?" The dot product of Q and K measures similarity —
  vectors pointing the same direction score high.

- **Scores vs. weights** — scores are raw dot products (any value, positive or
  negative). Weights are after softmax — proper probabilities between 0 and 1
  that sum to 1 per row. Weights are what actually multiply the values.

- **What is learned in attention?** — the projection matrices W_Q, W_K, W_V,
  W_O. They encode the *strategy* for projecting tokens into query/key/value
  space. The actual attention pattern (who attends to whom) is computed fresh
  for every input. The model learns *what to look for*, not *who to look at*.

- **Why multi-head?** — each head can learn to attend to different things
  (syntax, semantics, proximity). One big W_Q matrix stores all heads'
  projections side-by-side; after projection, the result is sliced into
  per-head chunks. One big matmul instead of many small ones — same math,
  more efficient.

- **Causal masking** — required for autoregressive models in both training and
  inference. During training, the model predicts every position simultaneously
  and the mask prevents cheating. During inference, the mask is still needed
  because the weights were learned with it in place — removing it would
  produce completely different (garbage) attention patterns.

- **Why "transformer"?** — each layer transforms every token's representation
  by mixing in information from the entire sequence at once. Before
  transformers, RNNs processed tokens sequentially — token 50 could only know
  about token 1 if that information survived 49 steps. Self-attention lets
  every token look at every other token directly.

- **Why multiple layers (depth)?** — each layer can only do limited
  transformation. Stacking layers lets the model compose simple
  transformations into complex reasoning. "Deep" in deep learning literally
  means many layers. Early layers tend to learn syntax, middle layers
  semantics, later layers task-specific predictions — but this specialization
  is emergent, not designed.

- **Backpropagation across layers** — uses the chain rule from calculus. Each
  operation in the forward pass has a known derivative. Chain them all
  together backward and you get a gradient for every weight. Every learnable
  parameter in the entire model gets updated simultaneously in one training
  step.

## File structure

```
src/
  lib.rs          — crate root, exports all modules
  main.rs         — placeholder main binary
  tokenizer.rs    — the BPE tokenizer (stage 1)
  tensor.rs       — the tensor type with Display impl (stage 2)
  embedding.rs    — the embedding lookup table (stage 3)
  layer_norm.rs   — layer normalization (stage 4)
  attention.rs    — softmax, causal mask, single-head and multi-head attention, 8 unit tests
  bin/
    bpe_playground.rs — CLI playground for the tokenizer
```
