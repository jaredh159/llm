# Baby LLM

A small but real GPT-style language model, built **from scratch in Rust** — no
PyTorch, no `tch`, no `ndarray`, no autograd crate, nothing that touches machine
learning. Every tensor op, every layer, and every line of the backward pass is
hand-written. The only third-party dependencies are non-ML plumbing: `regex` for
pre-tokenization and `serde`/`bincode` for serializing checkpoints.

This is a learning project. The goal was never to compete with a real model — it
was to understand a transformer well enough to rebuild one, one primitive at a
time, and to be able to explain *why* every piece is there.

## How it was built

The project was worked through incrementally, in ~20 stages, each one a single
concept implemented and tested before moving on. The method:

- **Test-driven, one red test at a time.** Each new piece of math started as a
  failing unit test (often a hand-computed gradient check) and wasn't considered
  done until it passed.
- **AI as a Socratic teacher, human writes the code.** Claude acted as a guide —
  writing failing tests, sketching function signatures, explaining the concept,
  and critiquing afterward — but every line of the actual implementation was
  written by hand. The point was to learn by doing, not to autocomplete a
  transformer. (The working agreement lives in [`CLAUDE.md`](./CLAUDE.md).)
- **A post-mortem per stage.** After each stage wrapped, a retrospective was
  written up — what got built, what was confusing, what was tricky, what the
  tests pinned down. Those documents are the real story of the project; see the
  stage list below.

## What's in it

The full forward and backward path of a decoder-only transformer, from raw bytes
to a trained model that generates text:

- **BPE tokenizer** — byte-pair encoding trained on the corpus, with an
  end-of-sequence token.
- **Tensors** — a minimal n-d array type with the matmul / broadcast / reduction
  ops the rest of the model needs.
- **Embeddings** — token + positional embeddings.
- **Layer normalization** — including the backward pass.
- **Multi-head self-attention** — causal masking, scaled dot-product, multiple
  heads, plus **QK-LayerNorm** (normalizing Q and K before the dot product to
  bound attention logits).
- **Feed-forward network** — the position-wise MLP.
- **Transformer block** — residual connections wiring attention + FFN + norms
  together.
- **GPT model** — the full stack, tied output projection, and sampling-based text
  generation.
- **Cross-entropy loss** and a complete **hand-derived backward pass** for every
  component above.
- **Training** — Adam, a warmup + cosine learning-rate schedule, gradient
  clipping, batched gradient accumulation, activation caching, and checkpointing
  to disk.

It trains on a corpus of archaic-English text (17th–19th century Quaker writing
and the King James Bible — same register, different content), so the samples come
out sounding like the source.

## A representative war story

Around stage 20 the model hit a wall: training loss plateaued and the attention
distributions had collapsed — every head was attending to essentially one
position, the attention entropy floored out near zero, and the model couldn't
learn. The fix was **QK-LayerNorm**: layer-normalizing the query and key vectors
before the `Q·Kᵀ` dot product bounds the logit magnitudes and keeps softmax out
of its saturated regime. Attention entropy stabilized, the plateau broke, and the
loss resumed falling. The full investigation and fix are written up in
[stage 20](./20_qk_layernorm.md).

That arc — observe a pathology, form a hypothesis, test it, fix it — is the kind
of thing this project was built to make legible.

## Build & run

```sh
# build everything
cargo build --release

# run the test suite (the gradient checks live here)
cargo test

# train a model (writes a checkpoint to disk)
cargo run --release --bin train

# generate text from a checkpoint
cargo run --release --bin generate_playground

# poke at the tokenizer
cargo run --release --bin bpe_playground
```

## The journey, stage by stage

Each link is the post-mortem written after that stage:

1. [BPE Tokenizer](./01_tokenizer.md)
2. [Tensors](./02_tensors.md)
3. [Embeddings](./03_embeddings.md)
4. [Layer Normalization](./04_layer_norm.md)
5. [Multi-Head Self-Attention](./05_attention.md)
6. [Feed-Forward Network](./06_ffn.md)
7. [Transformer Block](./07_transformer_block.md)
8. [GPT Model & Text Generation](./08_gpt_model.md)
9. [Cross-Entropy Loss](./09_loss.md)
10. Backward pass — [primitives](./10a_backward_primitives.md),
    [components](./10b_component_backwards.md),
    [full model](./10c_full_model_backward.md)
11. [Optimizer & Training Loop](./11_optimizer_training_loop.md)
12. [Random Init & Windowed Sampling](./12_random_init_and_windowing.md)
13. [Train For Real](./13_train_for_real.md)
14. [Adam & Learning-Rate Schedule](./14_adam_and_lr_schedule.md)
15. [Performance Pass](./15_performance_pass.md)
16. [Activation Caching](./16_activation_caching.md)
17. [Checkpointing & Gradient Clipping](./17_checkpointing.md)
18. [Forward Pass Walkthrough](./18_forward_pass_walkthrough.md)
19. [Multi-Document Corpus + EOS](./19_multi_doc_corpus.md)
20. [QK-LayerNorm — Attention Entropy Collapse Fix](./20_qk_layernorm.md)
