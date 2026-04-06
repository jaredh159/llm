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
- [Stage 7: Transformer Block](./07_transformer_block.md) — complete

## Next up

The full GPT model. Stack N transformer blocks and wire in embeddings and output
projection to get a complete forward pass:

1. **Model struct** — holds token embeddings, positional embeddings, a
   `Vec<TransformerBlock>`, a final layer norm, and an output projection matrix.

2. **Forward pass** — embed tokens → add positional embeddings → pass through
   N transformer blocks → final layer norm → project to vocabulary logits.

## Open questions

- **Training vs. inference only?** — undecided whether to implement backpropagation
  and training, or just build the forward pass and load pretrained weights. The
  architecture is the same either way until the full forward pass is complete, so
  the decision can wait. Leaning toward doing everything if scope is manageable.
