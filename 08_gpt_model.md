# Stage 8: GPT Model & Text Generation

## What we built

The complete GPT model and inference pipeline — everything needed to go from
token IDs in to predicted text out. This stage wires together all previous
components (embeddings, transformer blocks, layer norm) into a single `Gpt`
struct, adds the output projection layer, and builds sampling and generation
on top.

- **Gpt struct** (`src/gpt.rs`) — holds the full model: token embeddings,
  positional embeddings, a `Vec<TransformerBlock>`, a final `LayerNorm`, and
  an output projection matrix `[d_model, vocab_size]`.

- **Gpt::forward()** — the complete forward pass in 6 steps:
  1. Look up token embeddings
  2. Look up positional embeddings for positions 0..seq_len
  3. Add them together
  4. Pass through each transformer block in sequence
  5. Apply final layer norm
  6. Multiply by output projection to get logits `[seq_len, vocab_size]`

- **sample()** (`src/generate.rs`) — weighted random selection from a
  probability distribution. Walks the cumulative sum of probabilities until
  exceeding a provided random value. Takes randomness as a parameter for
  testability.

- **generate()** (`src/generate.rs`) — the autoregressive generation loop.
  Repeatedly calls forward, extracts the last row of logits, applies softmax,
  samples a token, and appends it to the sequence.

- **Tensor::reshape()** (`src/tensor.rs`) — reshapes a tensor to a new shape
  with the same total element count. Needed to convert between 1D and 2D for
  softmax compatibility.

- **Tensor::softmax()** — moved from a free function in `attention.rs` to a
  method on `Tensor`, since it's now used by both attention and generation.

- **generate_playground** (`src/bin/generate_playground.rs`) — CLI binary that
  trains a tokenizer, builds a model, and generates text from a prompt. Produces
  gibberish with untrained weights, but exercises the full end-to-end pipeline.

## Build order

1. **Gpt struct and new()** — test verified all field dimensions: token
   embedding `[vocab_size, d_model]`, positional embedding `[max_seq_len,
   d_model]`, correct number of blocks, output projection `[d_model,
   vocab_size]`.

2. **Gpt::forward()** — three tests of increasing specificity:
   - Shape test: 3 tokens in, logits shape `[3, vocab_size]` out.
   - Known weights with zero projection: verified embed + position + norm
     pipeline produces all-zero logits.
   - Known weights with nonzero projection: hand-traced the full math through
     layer norm and matmul to verify exact logit values.

3. **sample()** — three tests: low rand picks first bucket, cumulative
   distribution walk picks correct buckets at various thresholds, deterministic
   distribution (all probability on one token) always picks that token.

4. **generate()** — two tests: one verified output length (original tokens +
   generated tokens), another used a biased output projection to verify the
   model repeatedly generates the dominant token.

5. **Refactors** — moved softmax from free function to Tensor method, added
   reshape, built the playground binary.

## Struggles and lessons

- **pos_emb vs token_emb typo** — first implementation of forward accidentally
  used `self.token_emb` for the positional lookup instead of `self.pos_emb`.
  An easy mistake when the two embedding tables have identical APIs.

- **0..=num_heads vs 0..num_layers** — initial constructor used the wrong
  variable and an inclusive range for building the blocks vector. Two bugs in
  one line.

- **1D vs 2D tensor confusion** — softmax expects a 2D tensor (it operates
  row-wise), but `Tensor::row()` returns 1D. Required reshaping back and forth:
  1D → `[1, vocab_size]` for softmax, then back to `[vocab_size]` for sample.
  The data is identical either way — reshape is just metadata bookkeeping.

## Discussions

- **What forward() returns and why** — the model returns logits for *every*
  input position, not just the last one. Shape is `[seq_len, vocab_size]`. For
  generation, only the last row matters (the prediction for what comes next).
  The other rows are needed during training, where the model predicts every
  next token simultaneously and computes loss at all positions in parallel.

- **Logits** — raw unnormalized scores from the model's final layer. The name
  comes from "log-odds" in statistics but in deep learning just means "scores
  before softmax." Can be any real number, positive or negative. Softmax
  converts them to a proper probability distribution.

- **How sampling works** — softmax produces a probability for each token in the
  vocabulary. Sampling picks a token randomly, weighted by those probabilities.
  The cumulative sum approach gives each token a "slice" of the [0, 1) range
  proportional to its probability. A token with 70% probability owns 70% of
  the range, so a uniform random draw picks it 70% of the time. Not uniform
  random — heavily weighted toward likely tokens.

- **Temperature, top-k, top-p** — raw sampling can occasionally pick unlikely
  tokens from the long tail. Temperature (dividing logits before softmax) makes
  the distribution spikier or flatter. Top-k zeroes out all but the k most
  probable tokens. Top-p (nucleus sampling) keeps the smallest set summing to
  at least p probability. These all narrow the sampling window to prevent
  gibberish.

- **Determinism** — the model's forward pass is pure deterministic math. The
  only source of randomness is the sampling step. With greedy decoding (always
  pick the highest-probability token), the same input produces identical output
  every time. LLMs are "non-deterministic" by design choice, not by nature.

- **The generation loop** — one call to forward = one new token. The sequence
  grows each step: `[A, B, C]` → forward → sample `D` → `[A, B, C, D]` →
  forward → sample `E` → ... This continues until a stop token or the context
  window limit (`max_seq_len`).

- **KV caching** — in practice, re-running the full sequence through forward
  on every step is wasteful. KV caching stores the key/value tensors from
  attention at each layer, so subsequent steps only process the new token.
  The first call processes all N tokens; every call after processes just 1.
  These caches can consume tens of gigabytes of GPU memory at scale.

- **Hidden state** — the conventional name for the tensor flowing through the
  transformer blocks. After combining token + positional embeddings, it's no
  longer "embeddings" — it's an internal representation being progressively
  transformed. Most implementations call it `x`. "Hidden" means internal to
  the model (not visible to the user). HuggingFace uses `hidden_states`.

- **Final layer norm** — GPT-2 uses pre-norm (norm before each sub-layer
  inside the block), which means the output of the last block is un-normalized
  (the residual connection adds back the un-normed input). The final norm is
  essentially an off-by-one cleanup. Post-norm architectures (original
  transformer) don't need this extra step since each block norms its output.

- **Dropout** — GPT-2 uses dropout (after attention weights, after sub-layer
  outputs, after the embedding sum) to prevent overfitting during training.
  Skipped here because dropout is turned off at inference time — it would be
  a no-op in the forward pass. Would need to be added for training.

- **Where softmax and sampling live** — the model is a pure function from
  tokens to logits. Softmax, sampling, and the generation loop live outside
  the model. This is a clean architectural boundary: the model predicts, the
  calling code decides how to interpret and act on those predictions. Different
  decoding strategies (greedy, sampling, beam search) can wrap the same model.

## File structure

```
src/
  lib.rs               — crate root, exports all modules
  main.rs              — placeholder main binary
  tokenizer.rs         — the BPE tokenizer (stage 1)
  tensor.rs            — tensor type with softmax, reshape, and Display (stages 2, 8)
  embedding.rs         — the embedding lookup table (stage 3)
  layer_norm.rs        — layer normalization (stage 4)
  attention.rs         — causal mask, single/multi-head attention (stage 5)
  ffn.rs               — feed-forward network (stage 6)
  transformer_block.rs — transformer block with residual connections (stage 7)
  gpt.rs               — full GPT model struct and forward pass (stage 8)
  generate.rs          — sample() and generate() for text generation (stage 8)
  bin/
    bpe_playground.rs      — CLI playground for the tokenizer
    generate_playground.rs — CLI playground for end-to-end text generation
```
