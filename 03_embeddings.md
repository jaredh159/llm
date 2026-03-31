# Stage 3: Embeddings

## What we built

A generic embedding lookup table in Rust — the bridge between discrete IDs
(tokens, positions) and the continuous vector space where neural networks
operate. The embedding lives in `src/embedding.rs` and consists of:

- **Embedding struct** — holds a single 2D `Tensor` weight matrix of shape
  `[num_entries, embed_dim]`, where each row is the embedding vector for one
  entry
- **new()** — creates the table initialized to zeros (TODO: random init)
- **num_entries(), embed_dim()** — accessors derived from the weight tensor's
  shape, not stored redundantly
- **set_weight()** — manually write an embedding vector for a given entry
  (test helper). Validates that `values.len() == embed_dim`
- **lookup()** — retrieve the embedding vector for a single ID as a 1D tensor,
  delegates to `Tensor::row()`
- **forward()** — the standard neural network layer interface: takes a slice of
  IDs, returns a 2D tensor of shape `[seq_len, embed_dim]` with the
  corresponding embedding vectors stacked as rows

## Build order

1. **Struct and new()** — created the `Embedding` struct with a weight tensor,
   `new()` constructor, and `num_entries()`/`embed_dim()` accessors. Initially
   named `vocab_size`, renamed to `num_entries` after discussing generality.

2. **set_weight() and lookup()** — `set_weight()` iterates over columns to set
   values via `Tensor::set()`. `lookup()` is a one-liner delegating to
   `Tensor::row()`. Discussed alternatives to `set_weight()` (public field,
   `pub(crate)`, `from_weight()` constructor) — kept it as a simple test helper.

3. **forward()** — the batched lookup. Two nested loops: outer over token
   positions in the sequence, inner over embedding dimensions. Reads from
   `weight` using the token ID as the row, writes to `output` using the
   sequence position as the row. Initially had a bug using the token ID as both
   the read and write row index, causing out-of-bounds panics.

4. **Token + positional embedding test** — no new code, just a conceptual
   checkpoint test showing two `Embedding` tables (one for tokens, one for
   positions) combined via `Tensor::add()`. Demonstrates the real transformer
   input pipeline.

## Struggles and lessons

- **forward() index confusion** — first attempt used `*id` (the token ID) as
  the output row index instead of `tok_idx` (the position in the sequence).
  The token ID indexes into the *weight table*, but the sequence position
  indexes into the *output tensor*. Two different coordinate systems operating
  simultaneously.

- **Generalization instinct** — initially named `vocab_size`, but recognized
  that embeddings are a general concept (positions, users, products — anything
  with an integer ID). Renamed to `num_entries` so the struct honestly
  represents what it is, with domain context provided at the usage site
  (e.g., `self.vocab.num_entries()`).

## Discussions

- **What is an embedding?** — a way to represent something discrete (a word, a
  position, a user) as a point in continuous multidimensional space. The term
  comes from mathematics (embedding one space into another). You're taking a
  finite set and mapping it into R^n. Neural networks operate on continuous
  math, so the embedding is the bridge from the symbolic world into the
  numerical world where matrix multiplications and gradients work.

- **Why high-dimensional?** — 2D isn't enough room to capture all the nuanced
  relationships between 50,000 tokens without conflicts. More dimensions =
  more relationships can coexist. GPT-2 uses 768 dimensions, GPT-3 uses
  12,288. Geometric intuitions from 2D/3D (distance, direction, clusters) all
  generalize to higher dimensions — only visualization breaks down.

- **How are embeddings learned?** — initialized as random vectors. During
  training, the model predicts text, measures error, and backpropagation
  nudges every weight (including embedding vectors) to reduce that error.
  Over billions of examples, tokens that appear in similar contexts drift
  toward each other in the space. Nobody tells the model what the dimensions
  mean — structure emerges from the training signal.

- **What are positional embeddings?** — a second embedding table where the ID
  is the position in the sequence (0, 1, 2, ...) rather than the token ID.
  The vector for each position is added element-wise to the token embedding,
  so the result encodes both *what* a token is and *where* it is. Without
  this, the model can't distinguish "dog bites man" from "man bites dog"
  because attention treats input as an unordered set.

- **Why "learned" positional embeddings?** — "learned" describes the content
  of the vectors, not the position indices (which are always just 0, 1, 2...).
  The model discovers during training what patterns positions encode — maybe
  adjacent positions get similar vectors, maybe early positions behave
  differently from later ones. The alternative is sinusoidal encodings (fixed
  formula, no learning), which also work. Newer models use RoPE (rotary
  position embeddings), which encodes relative distance without a fixed table.

- **Positional embeddings and context window** — the number of rows in the
  positional embedding table is exactly the maximum context length. GPT-2 has
  1024 rows = 1024-token context window. No row for position 1025 means the
  model simply can't handle sequences that long. This hard limit is one reason
  newer architectures moved away from learned positional embeddings.

- **"Forward" as jargon** — the standard name for "run this layer's
  computation." A neural network is a pipeline of layers; data flows forward
  through each one (the forward pass). The opposite is the backward pass,
  where error signals flow backward to update weights during training. Every
  layer has a `forward` method — it's the universal interface.

- **Naming: vocab_size vs num_entries** — the embedding concept is generic
  (PyTorch uses `num_embeddings`). Naming it `vocab_size` bakes in one
  specific use case. `num_entries` keeps the struct honest; domain context
  comes from how it's used (e.g., a field named `vocab` or `positions`).

## File structure

```
src/
  lib.rs          — crate root, exports tokenizer, tensor, and embedding modules
  main.rs         — placeholder main binary
  tokenizer.rs    — the BPE tokenizer (stage 1)
  tensor.rs       — the tensor type (stage 2)
  embedding.rs    — the embedding lookup table and 4 unit tests
  bin/
    bpe_playground.rs — CLI playground for the tokenizer
```
