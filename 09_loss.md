# Stage 9: Cross-Entropy Loss

## What we built

The loss function and its gradient — the first piece of the training system. Everything
before this stage produced a pure forward pass (tokens → logits → sampled output). This
stage adds the ability to score how wrong the model's predictions are and to compute the
gradient of that score with respect to the logits. That gradient is the "entry point" of
backpropagation: every weight gradient we compute in Stage 10 will be derived from this
one by walking the model backward.

- **`cross_entropy()`** (`src/loss.rs`) — takes `logits` of shape `[seq_len, vocab_size]`
  and `targets` of length `seq_len`, returns the scalar mean loss across positions. Uses
  the shortcut `-ln(softmax(logits)[target])` at each row instead of the general
  cross-entropy formula, since targets are always one-hot (exactly one correct answer per
  position).

- **`cross_entropy_backward()`** (`src/loss.rs`) — the gradient of `cross_entropy` with
  respect to the logits. Returns a tensor of the same shape `[seq_len, vocab_size]`.
  Uses the famously clean closed form that arises when cross-entropy is composed with
  softmax:

  ```
  dL/dlogits = (softmax(logits) - onehot(targets)) / n
  ```

  Implementation avoids materializing the one-hot vector by just subtracting `1.0` from
  the target slot of each row in the softmax output, then scaling the whole tensor by
  `1/n`.

- **`make_training_pair()`** (`src/training.rs`) — the "shift by one" operation that
  turns a raw token stream into `(inputs, targets)` for next-token prediction training.
  Given `[A, B, C, D]`, returns `([A, B, C], [B, C, D])` — each `targets[i]` is the
  token that should follow `inputs[i]`. This is what bridges tokenized text and
  `cross_entropy`.

- **Integration test: untrained model → `ln(vocab_size)` loss** (`src/training.rs`) —
  with all-zero weights, zeros propagate cleanly through every component (layer norm's
  epsilon prevents the NaN, causal-masked softmax stays valid, ReLU(0)=0). The final
  logits are all zeros, softmax gives a uniform `1/V` distribution at every position,
  and cross-entropy is exactly `-ln(1/V) = ln(V)` regardless of what the targets are.
  This is the "random guessing baseline" that every future training run can be compared
  against.

- **`numerical_gradient()` helper** (`src/loss.rs` test module) — a reusable testing
  tool that computes a central-difference approximation of a gradient using only a
  forward function: `(f(x + ε) - f(x - ε)) / 2ε` for each element of the input. Takes
  any scalar function `Fn(&Tensor) -> f32` as a closure, so the same helper will be
  reusable for verifying every future backward function in Stage 10.

- **`cross_entropy_backward_matches_numerical_gradient` test** — independently verifies
  the analytical gradient against the numerical one on non-trivial logits. This is the
  strongest correctness check we can do for a hand-derived backward function: if
  `cross_entropy` is correct (easy to eyeball) and the analytical and numerical
  gradients agree, `cross_entropy_backward` is correct too.

## Build order

1. **`cross_entropy` — single-position uniform case.** First test: `[0, 0, 0]` logits,
   target 1, expected loss `-ln(1/3) ≈ 1.0986`. Forced the implementation to wire
   softmax → lookup → `-ln` for one row.

2. **Averaging across positions.** Second test with two rows where one was nearly
   perfect (loss ≈ 0) and one was catastrophically wrong (loss ≈ 10), asserting the
   mean was ≈5. Exercised the averaging behavior that the single-row test couldn't.

3. **Refactor to bulk softmax.** Initial implementation softmax'd each row individually
   with a reshape dance. Simplified to `logits.softmax()` once, then iterate over
   `rows()`. One softmax call, no reshaping, reads as "softmax the whole thing, then
   look up the target probability at each row."

4. **`make_training_pair`.** Small utility with one test: `[10, 20, 30, 40]` → `([10,
   20, 30], [20, 30, 40])`. Lives in `src/training.rs` as the first resident of a new
   module that will accumulate training-related code.

5. **Integration test: untrained model has maximum-entropy loss.** Wired together
   `Gpt::new`, `forward`, `make_training_pair`, and `cross_entropy` for the first time.
   Asserted that a zero-weighted model produces exactly `ln(vocab_size)` loss on any
   token stream. This was the first moment a real forward pass produced a real loss
   value in this project.

6. **`cross_entropy_backward` — single-position test.** Introduced the formula
   `(softmax - onehot) / n`, then a one-position test: uniform logits, target 1, expected
   gradient `[1/3, -2/3, 1/3]`. Hand-verifiable.

7. **Caught the `/n` ordering bug.** Implementation initially divided by `n` first,
   then subtracted `1.0` at the target slot. Algebraically wrong: `softmax/n - 1 ≠
   (softmax - 1) / n`. The single-position test didn't catch it because `n=1` makes the
   division a no-op. Added a two-position test to expose the bug. Fix: subtract first,
   then scale by `1/n` — mirrors the formula's parentheses directly.

8. **`numerical_gradient` helper + verification test.** Before moving on to the next
   backward function, built a reusable gradient-check helper. Verified
   `cross_entropy_backward` against it on non-trivial logits. This is a tool that will
   pay off throughout Stage 10 — every hand-derived backward function can now be
   independently validated against a brute-force baseline.

## Struggles and lessons

- **The `/n` ordering bug.** The formula `(softmax - onehot) / n` is parenthesized for
  a reason: the subtraction happens *before* the division. First implementation divided
  the whole softmax by `n`, then subtracted `1.0` at the target slot, which is
  equivalent to `softmax/n - 1`, not `(softmax - 1)/n = softmax/n - 1/n`. The magnitude
  at the correct slot was off by a factor of roughly `n`. The lesson: when a formula has
  parentheses, implementing the operations in the wrong order is a very easy bug, and
  **single-example tests with `n=1` cannot catch scaling bugs** because the scaling
  factor is an identity. Multi-position tests with different values of `n` are required.

- **Why the untrained-model test works without producing NaNs.** Zero weights flow
  through every component of the model without producing NaN only because of
  careful-seeming details that were noticed at the time the components were built. Layer
  norm's `EPS = 1e-5` prevents division by zero when variance is zero. Causal-masked
  softmax stays valid even with all-zero scores (each row has at least one non-masked
  slot, so the softmax denominator is never zero). ReLU(0) = 0 propagates cleanly
  through the FFN. All of this had to be verified by tracing through the code before
  writing the integration test — if any one of them had a NaN-producing edge case, the
  test would have failed inscrutably.

- **`cross_entropy` and `cross_entropy_backward` are siblings, not parent/child.** They
  both take `(logits, targets)` and produce different outputs from the same inputs.
  Neither calls the other. The word "backward" in `cross_entropy_backward` refers to the
  function's role in the backward pass of backprop, not to "undoing" the forward
  function. `cross_entropy_backward` is the *derivative* of `cross_entropy`, computed
  directly from a hand-derived formula, not a reversal of its internal steps.

- **Debug prints as a learning aid.** Kept `println!` / `dbg!` statements in the
  working code to visualize data flowing through at each step. These are deliberate
  working aids, not oversight — they get cleaned up at commit time.

## Discussions

- **Scalar loss, tensor gradient.** The key insight about how backprop can carry enough
  information to update millions of weights from a single scalar: the loss itself is
  scalar, but the *gradient of the loss* is a tensor with the same shape as all the
  weights combined. The nuance doesn't live in the scalar — it lives in the computation
  graph that produced the scalar. Backprop walks that graph in reverse using the chain
  rule, and at each node the local derivative fans the gradient back out into the shape
  of the upstream inputs. By the time you get back to the embeddings, the "blame" for
  the loss has been routed to every weight that participated, weighted by how much each
  contributed. Analogy: a company's total profit is one number, but the gradient of
  profit with respect to each team's output is a per-team number, computed by tracing
  through the business operations.

- **Parallelism in training.** Teacher forcing + causal masking lets transformers score
  every position in a sequence simultaneously during training. For an input `[The, cat,
  sat, on, the, mat]`, one forward pass produces `seq_len` predictions in parallel
  (position 0 predicts `cat`, position 1 predicts `sat`, etc.), with the causal mask
  preventing each position from peeking at future tokens. This is why transformer
  training is so efficient relative to RNNs — one forward pass produces `seq_len`
  training signals. Teacher forcing means the model always sees the real previous
  tokens, not its own guesses. Batching adds another dimension of parallelism on top.

- **Causal language modeling vs masked language modeling.** GPT-style models use causal
  language modeling: predict every next token, with attention masked to prevent
  cheating. BERT-style models use masked language modeling: randomly replace 15% of
  tokens with `[MASK]` and predict them. Different training objectives, different
  shapes of loss, different downstream capabilities.

- **Leibniz notation (`dL/dx`).** The `d` is shorthand for "a tiny change in." `dL/dx`
  reads as "a tiny change in the loss divided by a tiny change in `x`" — the ratio of
  two tiny changes, which is a slope. That slope is the derivative: "how sensitive is
  the loss to this variable?" The numerator is always `dL` in backprop because the loss
  is the thing we're minimizing; the denominator varies (`dlogits`, `dw`, `dinput`, etc.)
  depending on which variable we're asking about. Pedantically, partial derivatives use
  `∂` instead of `d`, but most ML code and papers use `d` loosely.

- **The beautiful cross-entropy + softmax gradient.** When cross-entropy is composed
  with softmax, the derivative `dL/dlogits` has an unreasonably clean form:
  `softmax(logits) - onehot(target)`. All the `exp` and `log` and division in the
  forward pass cancel in the derivative. This is why every mature ML framework fuses
  softmax and cross-entropy into a single op: the backward pass is trivial, and you
  avoid computing tiny probabilities that would underflow in `-log(p)`. The intuition:
  "predicted distribution minus true distribution." Confident and right → gradient is
  near zero. Confident and wrong → gradient is huge and loud.

- **The `/n` factor.** Comes from the chain rule through the mean in the forward loss:
  `L = (1/n) * sum(L_i)`. Differentiating, the `(1/n)` comes along for the ride, and
  since only `L_i` depends on row `i` of the logits, the gradient at row `i` is
  `(1/n) * (softmax[i] - onehot[i])`. The `/n` applies uniformly to every element of
  the gradient tensor. Practically, this is what makes gradient magnitudes independent
  of sequence length — a batch of 1000 positions and a batch of 10 positions produce
  gradients of the same scale, so the learning rate stays stable across different batch
  configurations. Virtually every loss function in ML uses mean instead of sum for this
  reason.

- **One-hot vectors.** A way to represent a categorical value (like a token ID) as a
  probability distribution. `onehot(2)` in a vocab of 5 is `[0, 0, 1, 0, 0]` — a 1.0 at
  the correct class, zeros everywhere else. It's a maximally-confident "true
  distribution" that cross-entropy compares the model's softmax against. The general
  cross-entropy formula `H(p, q) = -sum p_i * log(q_i)` collapses to `-log(q[target])`
  when `p` is one-hot, because every term except the one at the correct index is zeroed
  out. This is why the implementation can use `row[targets[i]]` as a direct shortcut
  without materializing the zeros — it's mathematically identical to dotting with a
  one-hot vector.

- **Numerical gradient checking.** A brute-force, calculus-free way to compute a
  gradient by wiggling each input element and measuring how the output changes:
  `grad[i] ≈ (f(x + ε) - f(x - ε)) / 2ε`. It's `O(N)` forward passes where `N` is the
  input size, so it's useless at runtime (a 100M-parameter model would need 100M forward
  passes), but invaluable as a testing tool. The numerical gradient uses *only* the
  forward function, so if it disagrees with a hand-derived backward function, the bug is
  definitively in the backward function. Every serious ML framework has something like
  this (`torch.autograd.gradcheck`, `jax.test_util.check_grads`) because hand-derived
  backward functions are famously bug-prone. Choice of ε is tricky: too small and f32
  subtraction noise dominates (you're subtracting two nearly-identical numbers); too
  large and you're measuring the slope of a nearby secant instead of the tangent. `1e-3`
  with tolerance `1e-3` is a reasonable default for f32 in this project.

- **Why we took the detour to build numerical gradient checking before layer norm
  backward.** The next backward function on the critical path is `LayerNorm::backward`,
  which has to differentiate through mean, variance, and square root simultaneously —
  the closed form is messy and the derivation is error-prone. Building the
  `numerical_gradient` tool first means we can validate layer norm backward element-by-
  element as soon as it's written, rather than staring at tests that may reproduce the
  same bug as the implementation.

## File structure

```
src/
  lib.rs               — crate root, exports all modules (adds loss and training)
  tokenizer.rs         — the BPE tokenizer (stage 1)
  tensor.rs            — tensor type (stages 2, 8; gains matmul_backward in stage 10a)
  embedding.rs         — embedding lookup table (stage 3)
  layer_norm.rs        — layer normalization (stage 4)
  attention.rs         — causal mask and multi-head attention (stage 5)
  ffn.rs               — feed-forward network (stage 6)
  transformer_block.rs — transformer block with residual connections (stage 7)
  gpt.rs               — full GPT model and forward pass (stage 8)
  generate.rs          — sample() and generate() (stage 8)
  loss.rs              — cross_entropy, cross_entropy_backward, numerical_gradient (stage 9)
  training.rs          — make_training_pair and training-time integration tests (stage 9)
  bin/
    bpe_playground.rs      — CLI playground for the tokenizer
    generate_playground.rs — CLI playground for end-to-end text generation
```
