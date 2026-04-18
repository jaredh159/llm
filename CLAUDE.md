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

## Next up

**Stage 10: Backpropagation.** Push the gradient from `cross_entropy_backward` all the way
back through every operation in `Gpt::forward`, producing `dL/dw` for every learnable
parameter in the model. This is the biggest stage in the project and breaks into three
substages:

### Stage 10a: Backward Primitives

Hand-derived backward functions for each tensor / layer-level operation. These are the
reusable building blocks that every component backward function will compose.

- `Tensor::matmul_backward` — gradient through `Y = A @ B` (**already done**, lives
  alongside `matmul` in `tensor.rs`)
- `Tensor::softmax_backward` — gradient through row-wise softmax. The Jacobian is
  dense, but for the common "softmax → something" patterns the formula collapses. Needed
  inside attention.
- `Tensor::relu_backward` — trivial element-wise: pass gradient through where input > 0,
  zero elsewhere. Needed inside FFN.
- `LayerNorm::backward` — the scary one. Returns `(dL/dinput, dL/dgamma, dL/dbeta)`.
  Differentiating through mean, variance, and sqrt simultaneously makes the closed form
  messy. This is where the `numerical_gradient` tool from Stage 9 will really earn its
  keep.
- `Tensor::add_backward` (residual connections) — trivial pass-through: the gradient of
  an add-op flows identically to both inputs.
- Other small primitives as needed: `transpose_backward`, `reshape_backward`,
  `slice_cols_backward`, `concat_cols_backward`, `add_bias_backward`, `scale_backward`.
  Most are one-liners.

### Stage 10b: Component Backward Functions

Compose the primitives into backward methods on each model component. Each one mirrors
its `forward` method in reverse order.

- `FeedForward::backward` — relu, matmul, bias, matmul (in reverse). Composes
  `matmul_backward`, `relu_backward`, and `add_bias_backward`.
- `MultiHeadAttention::backward` — includes causal mask handling (the mask zeroes
  gradients in masked positions), head splitting/concatenation, and four matmuls
  (Q/K/V/O) each needing `matmul_backward`. Softmax backward lives inside here.
- `TransformerBlock::backward` — handles residual-connection gradients (gradient flows
  through *both* the sub-layer and the residual skip path, and gets summed back together
  at the input), plus composition of attention and FFN backwards with their layer norms.
- `Embedding::backward` — different from other backward functions because the forward
  pass is an index lookup, not a matmul. The gradient accumulates into rows of the
  embedding table based on which token IDs were used. Same logic for token and positional
  embeddings.

### Stage 10c: Full Model Backward

Wire the pieces into a single `Gpt::backward` that walks the whole model in reverse and
populates a gradient for every parameter.

- `Gpt::backward` — takes `dL/dlogits` from `cross_entropy_backward`, walks backward
  through the output projection matmul, final layer norm, each transformer block (in
  reverse order), embeddings. Returns or mutates a parallel "gradients" structure with
  the same shape as the model.
- **End-to-end gradient check** — the decisive test. Build a tiny model, run forward,
  compute loss, run backward, and verify every gradient matches the numerical gradient
  computed from only the forward pass. When this passes, backprop is done.

## Later

**Stage 11: Optimizer & Training Loop.** SGD is embarrassingly simple once backprop
exists: `w -= learning_rate * grad` for every weight. Then the training loop ties it all
together — pull a training window from the token stream, run forward, compute loss, run
backward, step the optimizer, repeat. First smoke test: verify the loss decreases over a
handful of steps.

**Stage 12: Training for Real.** Point it at `sample.txt`, run for enough steps that
something interesting happens, generate text periodically to watch the model transition
from random noise to vaguely-English-shaped output. The first time it produces a
recognizable word is the payoff for everything above.
