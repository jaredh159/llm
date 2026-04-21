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
- [Stage 12: Random Init & Windowed Sampling](./12_random_init_and_windowing.md) — complete

## Next up

**Stage 13: Train For Real (the binary).** Every primitive needed to train is
now built and tested — random init, windowed sampling, `train_step`, `generate`,
the BPE tokenizer. Stage 13 is where they all come together in a single
program: point `bin/train.rs` at `sample.txt`, run for enough steps that
something interesting happens, generate text periodically to watch the model
transition from random noise to fragments of the source text. The first time
it produces a recognizable word is the payoff for everything above.

The pieces (rough plan, likely to be refined as we go):

- **Load & tokenize `sample.txt`.** Read it to a string, run the BPE tokenizer
  we built in Stage 1 (probably with a small vocab — 100s, not 10000s, given
  the sample size), get a flat `Vec<usize>` of token IDs. One-time cost at
  startup. Decide where the trained tokenizer lives — probably train it
  inline at the top of the binary rather than serializing to disk.

- **Build & randomize the model.** `Gpt::new(...)` then
  `model.randomize_weights(&mut rng)`. The hyperparameter knobs to choose:
  `vocab_size` (set by the tokenizer), `context_len`, `d_model`, `num_heads`,
  `d_ff`, `num_layers`, the random seed, and `lr`. Start small — probably
  `d_model = 16` or `32`, 1–2 layers, `context_len = 8` or `16`. Bigger
  models train slower per step but learn more per step; we'll iterate.

- **The training loop.** `for step in 0..N`: pick a random offset via
  `rng.next_range(0, max_offset)`, slice with `sample_window`, run
  `train_step`, log the loss every K steps, run `generate::generate` every
  K' steps and print the output. Watching the generated samples evolve from
  gibberish → token salad → fragments of `sample.txt` is the whole point.

- **`bin/train.rs`** as the home for all of the above. Following the
  loose pattern of `bpe_playground.rs` and `generate_playground.rs`, but
  bigger and more "real" — this is a proper training program with side
  effects (logging, generated samples), not a one-shot scratchpad.

- **Honest expectations.** At `sample.txt`-scale (~130 bytes) and toy model
  sizes, we won't get coherent prose — we'll get a model that memorizes the
  sample and regurgitates fragments. That's the demonstration. Pushing
  beyond would require a larger corpus, a bigger model, and a better
  optimizer (Adam, LR schedule, weight decay), which is Stage 14+ territory
  if we ever go there.

- **Init scale revisit.** Stage 12 settled on `std = 0.2` because GPT-2's
  `0.02` underflowed at our toy scale. With real text and longer training,
  we may want to revisit — if generation stabilizes too quickly into
  nonsense attractors, the init is probably too hot.

The agent's role for Stage 13 is **lighter than usual**. The user wants to
write `bin/train.rs` themselves — every piece has been built, the wiring is
the payoff, and feeling the hyperparameter tradeoffs (lr, model size,
context, log/generation cadence) is part of the learning. Scaffold the file
with an outline of the program's phases (load → tokenize → init → loop →
log/generate) and `todo!()` placeholders, then step back. Help with concept
questions, debug stuck moments, but don't write the body.
