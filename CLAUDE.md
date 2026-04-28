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

The linked stage documents below are **post-mortems**, recorded *after* each stage
wraps up. They are an exhaustive retrospective recounting how the stage went — what
was built, questions that came up, things that were tricky, etc. They are **not**
specs or plans written at the start of a stage, and the agent should never try to
write or scaffold one at the beginning of a stage. Treat them as read-only historical
context.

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
- [Stage 14: Adam & Learning Rate Schedule](./14_adam_and_lr_schedule.md) — complete
- [Stage 15: Performance Pass](./15_performance_pass.md) — complete
- [Stage 16: Activation Caching](./16_activation_caching.md) — complete

## Next up

**Stage 17: Checkpointing.** Save/load for `Gpt` weights + `Adam` state
(`m`, `v`, `t`) + tokenizer + training step count, so a long training run
can be paused and resumed cleanly. Motivated by the "run overnight on a
schedule for weeks" use case — at our scale, total checkpoint size stays
under ~10MB, so it's cheap. The subtlety is *completeness*: forgetting
to save Adam state means resume spikes loss for N steps while the moment
buffers re-warm; forgetting to save step count means the LR schedule
resets to warmup. Needs an integration test asserting that
"resume-after-checkpoint" matches "continuous training" bit-for-bit.

**Gradient clipping** (cheap ~5-line addition — cap `||grad||₂` at a
threshold before the optimizer sees it) is worth slotting in somewhere
before serious training runs. Not a full stage; a sub-stage either
alongside Stage 17 or just before Stage 18.

**Stage 18+: Back to experimenting.** With activation caching +
checkpointing + gradient clipping + fast matmul, real experimentation
becomes tractable: bigger models (d_model 128-256, 8-12 layers), longer
context (256-512), larger corpora, weekend-scale training runs. **AdamW**
(Adam with decoupled weight decay) becomes relevant at whatever scale
shows actual overfitting signal — at that point it's a ~15-line upgrade.
