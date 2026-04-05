# Baby LLM

Building a toy but realistic LLM from scratch in Rust, purely for learning. Zero external
libraries except `regex` (needed for pre-tokenization).

## Workflow

The agent (Claude) acts as a teacher and guide. The human writes all implementation code.
The agent's role is to:

- Walk through each component of an LLM incrementally, one concept at a time
- Write failing unit tests that drive the next piece of implementation
- Provide function signatures and method stubs (empty body with a `//` comment)
- Scaffold new files and modules as needed
- Explain concepts gradually — don't reveal everything at once
- Give hints when stuck, not answers
- Critique implementations after they pass tests (`cc` = critique and continue)
- `rh` = read my code and give me a hint

The agent never writes implementation code. The human learns by doing.

Prefer one failing test at a time. Don't dump five red tests at once — break things into
the smallest incremental step that makes sense, so there's a single clear target to
implement before moving on.

## Progress

- [Stage 1: BPE Tokenizer](./01_tokenizer.md) — complete
- [Stage 2: Tensors](./02_tensors.md) — complete
- [Stage 3: Embeddings](./03_embeddings.md) — complete
- [Stage 4: Layer Normalization](./04_layer_norm.md) — complete
- [Stage 5: Multi-Head Self-Attention](./05_attention.md) — complete
- [Stage 6: Feed-Forward Network](./06_ffn.md) — complete

## Next up

The transformer block. Each block contains four components, and we'll build them
in this order:

1. **Layer normalization** — normalize values in each row to mean 0, variance 1,
   then apply learned scale/shift. Small and self-contained, good warmup. Needed
   before and after attention in each transformer block.

2. **Multi-head self-attention** — the core of the transformer. Each token looks
   at every other token and decides how much to attend to it. This is the big one
   conceptually and in code. Involves Q/K/V projections, scaled dot-product
   attention, masking (for autoregressive/causal models), and splitting into
   multiple heads.

3. **Feed-forward network** — a two-layer MLP (linear → activation → linear)
   applied independently to each token position. Simpler than attention but where
   a large fraction of the model's parameters live.

4. **Residual connections** — skip connections that add each sub-layer's input to
   its output. Simple mechanically (just tensor addition) but architecturally
   critical for training deep networks.

Once these four pieces are wired into a single transformer block, we stack N
blocks to form the full model, add a final output projection layer, and we have
a complete forward pass capable of inference.

## Open questions

- **Training vs. inference only?** — undecided whether to implement backpropagation
  and training, or just build the forward pass and load pretrained weights. The
  architecture is the same either way until the full forward pass is complete, so
  the decision can wait. Leaning toward doing everything if scope is manageable.
