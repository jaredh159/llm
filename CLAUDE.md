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
- [Stage 13: Train For Real](./13_train_for_real.md) — complete

## Next up

**Stage 14: Adam & Learning Rate Schedule.** Stage 13 successfully trained
on a real corpus and produced recognizable English fragments, but loss
plateaued around 5.5–6.0 (perplexity ~244) regardless of LR or step count
— the well-known limitation of vanilla SGD on transformers. This stage
upgrades the optimizer to **Adam** (per-parameter adaptive learning rates
with momentum and second-moment running averages) and adds a **learning
rate schedule** (warmup + decay). Both are standard practice for any real
LLM training and should let us push loss meaningfully below the SGD
plateau. Likely landed as one stage if the scope stays manageable; split
if either piece grows.

**Stage 15: Performance Pass.** Once Adam + LR schedule are in, training
faster matters more than ever — we want to iterate on hyperparameters and
watch the loss respond, and right now each `cargo run` is slow enough to
discourage experimentation. Stage 15 is a focused pass through the hot
paths to grab low-hanging optimization fruit. Not a rewrite, not a
rearchitect — just whatever speedups are cheap given the existing code
shape. Specific optimizations to attack are an open question and should
be picked at the start of the stage based on profiling, not preemptively
listed here.

**Stage 16+: Back to training.** With a real optimizer and a faster
training loop, return to the experimentation loop: bigger models, longer
context, larger corpora, more steps. The plateau-busting and speed
improvements from Stages 14–15 should make this much more tractable.
