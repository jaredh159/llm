# Stage 4: Layer Normalization

## What we built

A layer normalization module in Rust — the stabilizer that keeps values
well-behaved as they flow through the transformer's many layers. The layer norm
lives in `src/layer_norm.rs` and consists of:

- **LayerNorm struct** — holds two learnable tensors: `gamma` (scale) and `beta`
  (shift), both 1D with length `dim`. Epsilon is a constant (`1e-5`) rather than
  a per-instance field
- **new()** — creates a LayerNorm with gamma initialized to all 1s and beta to
  all 0s, so it starts as a pure normalization pass
- **forward()** — takes a 2D tensor of shape `[seq_len, dim]`, normalizes each
  row independently (mean 0, variance 1), then applies `gamma * normalized + beta`.
  Returns a new tensor of the same shape

## Build order

1. **Struct and new()** — defined the struct with `gamma`, `beta`, and `eps`
   fields. Constructor initializes gamma to ones, beta to zeros. First test
   verified shapes and initial values.

2. **forward() — single row** — implemented the four-step normalization pipeline:
   compute mean, compute variance, normalize `(x - mean) / sqrt(variance + eps)`,
   apply `gamma * normalized + beta`. Worked with flat data directly (slicing
   `input.data()` by row) rather than creating intermediate tensors per row.

3. **forward() — multiple rows** — verified that normalization works independently
   per row. Included an edge case where all values in a row are identical
   (variance = 0), exercising epsilon's role in preventing division by zero.

4. **forward() — learned gamma/beta** — set non-default gamma and beta values to
   verify the scale/shift step actually uses them. Confirms the full pipeline:
   normalize then transform.

5. **Epsilon refactor** — pulled `eps` off the struct and made it an associated
   constant (`LayerNorm::EPS`). Every layer norm in a real model uses the same
   epsilon, and it's never stored in weight files, so a constant is more honest
   than a configurable field.

## Struggles and lessons

- **Indexing into the output buffer** — first attempt used `row_start * col_idx`
  (multiplication) instead of `row_start + col_idx` (addition) when writing to
  the flat output vec. When `col_idx` was 0, every row's output was written to
  index 0. A classic off-by-one-character bug.

- **Epsilon sign** — initially wrote `variance - self.eps` instead of
  `variance + self.eps`. Epsilon is *added* to variance before taking the square
  root — it's a safety floor, not a reduction.

- **Whether to use tensor operations vs raw math** — considered using
  `Tensor::row()` to extract each row, but it creates intermediate tensors just
  to look at values. Slicing `input.data()` directly (same pattern as the
  embedding `forward()`) is simpler and avoids unnecessary allocations. Gamma and
  beta are accessed per-element via `Tensor::get()` since they're 1D lookups.

- **Where to put epsilon** — initially stored on the struct as an `f32` field.
  Questioned why it needed to be configurable per-instance. After discussing: in
  practice every layer norm in a model uses the same epsilon, and it's not stored
  in weight files. Refactored to an associated constant.

## Discussions

- **What is a transformer block?** — a repeating unit stacked N times to form the
  model. Each block does two things: attention (tokens look at each other) and a
  feed-forward network (each token processes independently). Layer normalization
  is applied before each of these two steps to keep values stable. The full flow
  inside one block: normalize → attention → add residual → normalize →
  feed-forward → add residual.

- **Where does layer norm fit?** — it's the first and simplest piece of the
  transformer block. Needed before both attention and the feed-forward network.
  Without it, values drift as they pass through dozens of stacked blocks, making
  training unstable.

- **Architecture vs training** — the transformer block (including layer norm) is
  the architecture — the blueprint for how numbers flow. It's needed for *both*
  training and inference. Training adds backpropagation (computing gradients and
  updating weights) on top of the same forward pass. Inference is just the
  forward pass with frozen weights.

- **What are gradients?** — a gradient for a weight is a number that says "if you
  nudge this weight up a tiny bit, does the model's error get better or worse,
  and by how much?" Training computes gradients for every weight (billions of
  them) and nudges them all a small step in the direction that reduces error.
  Repeat billions of times.

- **What gets learned during training?** — every learnable parameter in the
  model: embedding tables, layer norm's gamma and beta, attention's Q/K/V
  matrices, feed-forward weight matrices and biases. "7 billion parameters"
  means 7 billion f32 values that all get nudged by backpropagation each training
  step. Gamma and beta are a tiny fraction of the total.

- **Could we load real weights?** — yes. The architecture we're building matches
  real models (GPT-2, LLaMA). If we match a specific model's dimensions and layer
  count, we could load its published weights and run actual inference. A good
  eventual correctness test.

- **The four steps of layer norm:**
  1. **Mean** — the average of all values in the row
  2. **Variance** — average of squared distances from the mean (measures spread)
  3. **Normalize** — subtract mean, divide by sqrt(variance + epsilon). Centers
     values at 0 with unit variance
  4. **Scale and shift** — multiply by gamma, add beta. Learnable parameters that
     let the model partially undo the normalization per-dimension if that helps
     predictions

- **Why gamma and beta?** — pure normalization is a strong constraint. The model
  might not want exactly mean-0 variance-1 everywhere. Gamma and beta give it
  the freedom to scale and shift each dimension independently, while still
  benefiting from the stable starting point that normalization provides.

## File structure

```
src/
  lib.rs          — crate root, exports tokenizer, tensor, embedding, and layer_norm modules
  main.rs         — placeholder main binary
  tokenizer.rs    — the BPE tokenizer (stage 1)
  tensor.rs       — the tensor type (stage 2)
  embedding.rs    — the embedding lookup table (stage 3)
  layer_norm.rs   — layer normalization and 4 unit tests
  bin/
    bpe_playground.rs — CLI playground for the tokenizer
```
