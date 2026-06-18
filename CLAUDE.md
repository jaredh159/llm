# Baby LLM

Building a toy but realistic LLM from scratch in Rust, purely for learning. Zero external
libraries touching anything related to machine learning — utility crates for non-ML
plumbing (`regex` for pre-tokenization, `serde` + `bincode` for checkpoint serialization)
are fine.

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
- [Stage 17: Checkpointing (+ Gradient Clipping)](./17_checkpointing.md) — complete
- [Stage 18: Forward Pass Walkthrough (Conceptual)](./18_forward_pass_walkthrough.md) — complete
- [Stage 19: Multi-Document Corpus + EOS](./19_multi_doc_corpus.md) — complete
- [Stage 20: QK-LayerNorm (Attention Entropy Collapse Fix)](./20_qk_layernorm.md) — complete

## Next up

Stage 19's original plan bundled five phases. Phase 1 (multi-doc + EOS)
shipped as Stage 19; the remaining phases are restructured as their own
stages below. Stage 20 (now complete) split off into the
attention-entropy-collapse investigation + QK-LayerNorm fix once v3.0 /
v3.1 / v3.2 runs exposed it. Original methodology motivation still
stands: v2 (bigger than v1) trained for 10h+ and ended at eval 4.62 vs
v1's 3.82 on the same eval set, but each token was seen 55–66× during
training — so v1's better eval number is contaminated by memorization,
and v1-vs-v2 isn't unambiguous evidence of a better model. The
remaining stages fix the methodology before any more big-model
attempts.

### Stage 21: Held-out eval split

Today's `eval_windows` is sampled from the same `token_ids` the model
trains on. Eval measures memorization, not generalization. Stage 20
holds out a chunk of the corpus from both tokenizer training and
training-loop sampling, then builds a held-out-eval window set from
it. A parallel train-eval sample stays around — gap between train-eval
and held-out-eval = memorization signal.

Updated approach (vs Stage 19's original Phase 2 sketch) in light of
the corpus growth:
- **Hold out ~5% of *chapters* by stable hash of filename.**
  Deterministic across resumes, stable as new chapters are added.
  Chapter-grain is finer than whole-document (which would test
  cross-author generalization, not in-distribution generalization, at
  this corpus size).
- **Train the BPE tokenizer on a representative subset of *training*
  chapters** (~5–10MB), not the full 85MB. BPE is statistical —
  merges from a representative subset are essentially identical to
  merges from the full corpus, and full-corpus tokenizer training is
  painfully slow at the current `most_frequent_pair` impl. Held-out
  chapters must be excluded from the tokenizer-training subset to
  preserve causal isolation.
- **Pin the train-eval window sample** so it's stable across resumes.

### Corpus expansion (parallel content work, not coding)

A much larger Quaker corpus (~85–90MB) is being assembled and split
into per-chapter files, so EOS lands between every chapter. The entire
King James Version of the Bible is being added as a stylistically
related but distinct source — same archaic-English register, very
different content distribution.

With ~25M tokens at this size:
- v1 shape (~2M params) is roughly Chinchilla-optimal data.
- v2 shape (~5–7M params) becomes data-undertrained, but undertrained
  is a better failure mode than v2's prior memorization regime.
- Memorization regime drops from 55–66× per-token down to ~1.5× over
  a 300k-step × ctx-128 run. That alone is most of the methodology
  fix the post-v2 plan was reaching for.

Wall-clock cost of fresh init goes up — full-corpus encoding scales
with corpus size and the encoder isn't optimized for big inputs.
One-time per fresh init (then cached in checkpoint), but now a
multi-minute operation, not seconds.

### Stage 22: Training diagnostics

- Log unclipped gradient norm every `LOG_EVERY` (detects grad-clip
  saturation).
- Log per-layer mean attention entropy at eval time (tracks
  attention-circuit emergence — suspected culprit for v2's long
  mid-curve plateau).
- Persist full trajectory to `loss.csv` so the curve survives the
  run (v1's mid-curve is gone; v2's stdout was preserved by accident).

### Stage 23: Validation training run + scaling

- Re-calibrate ms/step on the new corpus and pipeline.
- Run at **v1 shape** (d=96, layers=4, heads=4, d_ff=256, ctx=128, no
  clip, lr=5e-3, ~250k steps) on the new pipeline as the methodology
  baseline. Quantify train-eval vs held-out-eval gap.
- Then scale carefully — one knob at a time. Skip the
  "stack-everything" config; v2 showed it's a trap at this corpus
  size.

### Later

Bigger models (d_model 128–256, 8–12 layers, ctx 256–512), weekend-scale
runs. **AdamW** becomes relevant once overfitting actually appears
(train-eval vs held-out-eval gap will tell us).

**Possible refactor.** Three places enumerate the full
parameter-tensor set (`zeros_for_adam`, `Adam::step`,
`clip_grad_norm`) with docstring warnings to keep them in sync. A
`GptGrads::iter_params()` (and `_mut`) iterator would collapse them
into one walk and remove the silent-desync failure mode. Worth doing
before adding any new model parameters (e.g., AdamW's auxiliary
state).
