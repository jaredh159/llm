# Stage 6: Feed-Forward Network

## What we built

The feed-forward network (FFN) — the second major sub-layer inside each
transformer block, alongside attention. The FFN lives in `src/ffn.rs` and
consists of:

- **Tensor::relu()** — element-wise activation: `max(0, x)`. The gating
  mechanism that makes the network non-linear. Works on any tensor shape since
  it operates on each element independently.

- **Tensor::add_bias()** — adds a 1D bias vector `[N]` to each row of a 2D
  tensor `[M, N]`. Broadcasting in its simplest form: repeat the same vector
  for every row.

- **FeedForward struct** — holds four learned parameters: two weight matrices
  (`w1`, `w2`) and two bias vectors (`b1`, `b2`). `w1`/`b1` form the expansion
  layer (`[d_model, d_ff]` and `[d_ff]`), `w2`/`b2` form the compression layer
  (`[d_ff, d_model]` and `[d_model]`).

- **FeedForward::forward()** — the full pipeline:
  `input × W1 + b1 → relu → × W2 + b2`. Expands each token's representation
  into a larger feature space, activates/deactivates features, then compresses
  back to model dimensions.

## Build order

1. **relu** — element-wise `max(0, x)`. A one-liner using `iter().map()`.
   Tested with a mix of negative, zero, and positive values.

2. **add_bias** — iterates over rows of a 2D tensor, adding the bias to each.
   Tested with a `[2, 3]` matrix and `[3]` bias.

3. **FeedForward struct and new()** — four fields initialized to zeros with
   correct shapes. Test verified all shapes match expectations.

4. **FeedForward::forward()** — wired together matmul, add_bias, and relu in
   the correct order. First test used all-zero weights (output must be zeros).
   Second test used identity weight matrices with a bias that pushes one feature
   negative, demonstrating ReLU's gating behavior.

## Struggles and lessons

- **Matmul order matters** — first attempt wrote `w1.matmul(input)` instead of
  `input.matmul(&w1)`. Matrix multiplication is not commutative — the inner
  dimensions must match. `W1` is `[d_model, d_ff]` and `input` is
  `[seq_len, d_model]`, so input must be on the left to get
  `[seq_len, d_model] × [d_model, d_ff] = [seq_len, d_ff]`.

- **Broadcasting vs expansion confusion** — initially thought `add_bias` would
  change the tensor's shape (expanding it to a larger dimension). It doesn't —
  the expansion happens in the matmul with W1. Bias addition keeps the same
  shape; it just adds a learned offset to every row.

## Discussions

- **What is an MLP?** — Multi-Layer Perceptron. A neural network made of
  stacked linear transformations with non-linear activations between them. The
  FFN is the simplest possible MLP: two linear layers with ReLU in between.
  Without the activation, two linear layers collapse into one (matrix
  multiplication is associative), making the extra layer pointless.

- **Attention vs FFN — the division of labor** — attention handles
  *communication* between token positions: each token looks at other tokens and
  pulls in relevant information. The FFN handles *computation* at each position
  independently: it processes what attention gathered and draws conclusions.
  Attention is "who should I listen to?"; FFN is "what do I make of what I
  heard?"

- **Why expand then compress?** — the expansion from `d_model` to `d_ff`
  (typically 4×) gives the model a large menu of learned features to check
  against. At `d_model=768` and `d_ff=3072`, the model gets 3072 independent
  feature detectors. ReLU selects which ones are active for the current input
  (maybe only 400 out of 3072 fire). The compression layer then combines the
  active features back into a `d_model`-sized representation.

- **The FFN as knowledge store** — the FFN's weight matrices hold most of a
  transformer's parameters. In GPT-2, attention has ~2.4M parameters per layer
  (four `d_model × d_model` matrices). The FFN has ~4.7M per layer (two
  `d_model × d_ff` matrices). Individual neurons in the expanded space have
  been found to correspond to interpretable concepts — sports, legal language,
  Python code — discovered by the model during training, not designed by
  engineers.

- **What's learned vs fixed?** — all four parameters in the FFN struct (w1, b1,
  w2, b2) are learned during training. ReLU is the only fixed operation — pure
  math, no learnable parameters. The weights learn what features to detect and
  how to combine them. The biases learn activation thresholds for each feature.

- **What biases do** — without a bias, a linear layer maps zero to zero. The
  bias shifts each output dimension by a learned amount, like the `b` in
  `y = mx + b`. In the FFN context, each bias value in `b1` sets the threshold
  for when its corresponding feature activates: a bias of -3 means the weighted
  combination of inputs must exceed 3 before ReLU lets it through.

- **Broadcasting** — not about changing shapes. When adding a `[3072]` bias to
  a `[seq_len, 3072]` matrix, the bias is conceptually repeated for each row.
  The result stays `[seq_len, 3072]`. Every token gets the same baseline offset.

## File structure

```
src/
  lib.rs          — crate root, exports all modules
  main.rs         — placeholder main binary
  tokenizer.rs    — the BPE tokenizer (stage 1)
  tensor.rs       — the tensor type with Display impl (stage 2)
  embedding.rs    — the embedding lookup table (stage 3)
  layer_norm.rs   — layer normalization (stage 4)
  attention.rs    — softmax, causal mask, single/multi-head attention (stage 5)
  ffn.rs          — feed-forward network: relu, add_bias, FeedForward struct, 5 unit tests
  bin/
    bpe_playground.rs — CLI playground for the tokenizer
```
