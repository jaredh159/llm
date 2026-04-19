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
- [Stage 9: Cross-Entropy Loss](./09_loss.md) — complete
- [Stage 10a: Backward Primitives](./10a_backward_primitives.md) — complete
- [Stage 10b: Component Backward Functions](./10b_component_backwards.md) — complete
- [Stage 10c: Full Model Backward](./10c_full_model_backward.md) — complete

## Next up

**Stage 11: Optimizer & Training Loop.** SGD is embarrassingly simple now that backprop
exists: `w -= learning_rate * grad` for every weight. The training loop ties it all
together — pull a training window from the token stream, run forward, compute loss, run
backward, step the optimizer, repeat. First smoke test: verify the loss decreases over a
handful of steps.

The pieces:

- An **SGD step** that, given a `Gpt` and its parallel `GptGrads`, applies
  `w -= lr * grad` to every parameter tensor (token/pos embeddings, each block's
  12 parameters, final_norm gamma/beta, output_proj). Mirrors the structure of
  `GptGrads`.
- A **training loop** that alternates `forward → cross_entropy → cross_entropy_backward
  → Gpt::backward → sgd_step` on input/target pairs drawn from the tokenized corpus.
- A **loss-decreases test** — the smoke test. A handful of steps on a fixed
  input/target pair should monotonically reduce the loss. If that holds, the
  gradient signs are right and the optimizer is wired correctly end-to-end.

## Later

**Stage 12: Training for Real.** Point it at `sample.txt`, run for enough steps that
something interesting happens, generate text periodically to watch the model transition
from random noise to vaguely-English-shaped output. The first time it produces a
recognizable word is the payoff for everything above.
