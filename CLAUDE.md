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
- [Stage 11: Optimizer & Training Loop](./11_optimizer_training_loop.md) — complete

## Next up

**Stage 12: Training for Real.** Point it at `sample.txt`, run for enough steps that
something interesting happens, generate text periodically to watch the model transition
from random noise to vaguely-English-shaped output. The first time it produces a
recognizable word is the payoff for everything above.

The pieces (rough plan, likely to be refined as we go):

- **Load & tokenize `sample.txt`**. Read it to a string, run the BPE tokenizer we
  built in Stage 1, get a flat `Vec<usize>` of token IDs. One-time cost at startup.
  Also needs a way to handle the fact that zero-initialized embeddings are a
  degenerate fixed point — we'll need **random non-zero weight init** (small Gaussian
  or uniform) before any real training can happen. This may warrant a small helper
  like `Gpt::new_randomized` or a `randomize_weights` method.

- **Training window sampler.** Each step, pick a `context_len`-sized window from the
  token stream (random offset, or sequential walk with wrap-around) and turn it into
  an `(inputs, targets)` pair via `make_training_pair`. Clean unit-test surface: given
  a fixed token stream and offset, assert the expected window comes out.

- **Real training loop.** `for step in 0..N { train_step(...) }`, with periodic loss
  logging (every K steps) and periodic text generation (every K' steps) using the
  existing `generate::generate` function. Watching the generated samples evolve from
  gibberish → token salad → something word-shaped is the whole point of this stage.

- **A `bin/train.rs` binary** that ties it all together: load, init, loop, log,
  generate. Following the pattern of `bpe_playground.rs` / `generate_playground.rs`.

- **Honest expectations.** At `sample.txt`-scale (~130 bytes) and toy model sizes
  (`d_model` ≤ 32, a few layers), we won't get coherent prose — we'll get a model
  that memorizes the sample and regurgitates fragments of it. That's fine; that's
  exactly the demonstration. Pushing beyond would require a larger corpus, a bigger
  model, and a better optimizer (Adam, LR schedule, weight decay), which is Stage 13+
  territory if we ever go there.
