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
was built, questions that came up, things that were tricky, etc.

- [Stage 1: BPE Tokenizer](./01_tokenizer.md)
- [Stage 2: Tensors](./02_tensors.md)
- [Stage 3: Embeddings](./03_embeddings.md)
- [Stage 4: Layer Normalization](./04_layer_norm.md)
- [Stage 5: Multi-Head Self-Attention](./05_attention.md)
- [Stage 6: Feed-Forward Network](./06_ffn.md)
- [Stage 7: Transformer Block](./07_transformer_block.md)
- [Stage 8: GPT Model & Text Generation](./08_gpt_model.md)
- [Stage 9: Cross-Entropy Loss](./09_loss.md)
- [Stage 10a: Backward Primitives](./10a_backward_primitives.md)
- [Stage 10b: Component Backward Functions](./10b_component_backwards.md)
- [Stage 10c: Full Model Backward](./10c_full_model_backward.md)
- [Stage 11: Optimizer & Training Loop](./11_optimizer_training_loop.md)
- [Stage 12: Random Init & Windowed Sampling](./12_random_init_and_windowing.md)
- [Stage 13: Train For Real](./13_train_for_real.md)
- [Stage 14: Adam & Learning Rate Schedule](./14_adam_and_lr_schedule.md)
- [Stage 15: Performance Pass](./15_performance_pass.md)
- [Stage 16: Activation Caching](./16_activation_caching.md)
- [Stage 17: Checkpointing (+ Gradient Clipping)](./17_checkpointing.md)
- [Stage 18: Forward Pass Walkthrough (Conceptual)](./18_forward_pass_walkthrough.md)
- [Stage 19: Multi-Document Corpus + EOS](./19_multi_doc_corpus.md)
- [Stage 20: QK-LayerNorm (Attention Entropy Collapse Fix)](./20_qk_layernorm.md)
