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
- [Stage 8: GPT Model & Text Generation](./08_gpt_model.md) — complete

## Next up

Training, starting with **cross-entropy loss** — the function that measures how wrong the
model's predictions are by comparing predicted probability distributions against actual
next tokens. After that: backpropagation, gradient descent, and the training loop.
