# Stage 12: Random Initialization & Windowed Sampling

## What we built

The two prerequisites for training on real text. Stage 11 proved the gradient
machinery works on a fixed `(inputs, targets)` pair starting from a manually-perturbed
zero init. This stage adds (a) a **principled, reproducible random init** that breaks
the all-zero degenerate fixed point automatically, and (b) a **windowed sampler** that
turns a flat token stream into an endless supply of training pairs. Combined with the
already-existing `train_step` and `generate`, the project now has every primitive it
needs to actually learn from `sample.txt` — that's Stage 13.

The capstone test for this stage is a pure integration check: build a randomized model,
synthesize a short repeating token stream, and run a couple hundred `train_step` calls
against random windows. Loss must drop substantially. If any new piece is broken — init
too large/small, window slice off-by-one, range sampler clipping the high end — the
test catches it.

- **`src/rng.rs` (new file)** — a tiny no-dependency PRNG and Gaussian sampler.
  - **`pub struct Rng { seed: u64, cached_next_gaussian: Option<f32> }`** — single
    state field (the xorshift state, doubling as the "seed") plus a one-slot cache for
    the second Box-Muller sample.
  - **`Rng::new(seed: u64)`** — constructs an RNG. Asserts `seed != 0` because
    xorshift64 has a degenerate cycle of length 1 at zero.
  - **`Rng::next_f32(&mut self) -> f32`** — xorshift64 with the canonical Marsaglia
    constants `(13, 7, 17)`. Returns `top_24_bits >> 40 / 2^24`, guaranteeing a result
    in `[0.0, 1.0)`.
  - **`Rng::next_gaussian(&mut self) -> f32`** — Box-Muller. On a "cold" call, draws
    two uniforms `u1, u2`, computes `radius = sqrt(-2 ln u1)` and `angle = 2π u2`,
    returns `radius * cos(angle)` and stashes `radius * sin(angle)` in the cache. On
    a "warm" call (cache present), returns the stashed sample and clears the slot.
    Halves the per-sample cost.
  - **`Rng::next_range(&mut self, low: usize, high: usize) -> usize`** — uniform
    integer in `[low, high)`. Built on `next_f32` (multiply-then-truncate, no modulo
    bias) for the training loop's offset draws.

- **`Tensor::randn(shape, std, rng) -> Tensor`** (`src/tensor.rs`) — constructor
  that allocates a fresh tensor of `shape`, filled with `N(0, std²)` samples.

- **`Tensor::randomize(&mut self, std, rng)`** (`src/tensor.rs`) — in-place variant
  that overwrites `self.data` with `N(0, std²)` samples without reallocating. This is
  what `Gpt::randomize_weights` actually uses, since `Gpt::new` already laid down the
  zero-filled buffers at the right shapes.

- **`Gpt::randomize_weights(&mut self, rng: &mut Rng)`** (`src/gpt.rs`) — replaces
  every weight matrix in the model with `N(0, 0.2²)` samples. Matrices touched:
  `token_emb`, `pos_emb`, `output_proj`, and per block `w_q`/`w_k`/`w_v`/`w_o`/
  `ff.w1`/`ff.w2`. LayerNorm `gamma` (already 1.0 from `LayerNorm::new`), LayerNorm
  `beta` (already 0.0), and FFN biases `b1`/`b2` (already 0.0) are left alone — those
  identity values are exactly what they want to start at.

  > **Note on init scale:** GPT-2 famously uses `std = 0.02`. We landed on `0.2`
  > (10× larger). At our toy scale (`d_model = 8` to `32`, 1–2 layers, no residual
  > scaling), the smaller init underflows the gradient signal too quickly; the
  > larger init trains visibly faster on the synthetic stream. This is not a
  > principled choice — it's "what worked at this scale." See discussion below.

- **`sample_window(tokens, offset, context_len) -> (Vec<usize>, Vec<usize>)`**
  (`src/training.rs`) — slices `context_len + 1` tokens starting at `offset` and
  pipes them through the existing `make_training_pair`. The `+1` is because
  next-token prediction needs one extra token at the end to serve as the final
  target. Out-of-range offsets panic on the slice itself — wraparound is the
  caller's responsibility.

- **`random_init_plus_windowed_sampling_reduces_loss` test** (`src/training.rs`,
  `#[cfg(test)]`) — the stage capstone. Builds an 8-vocab, 1-layer randomized
  model, synthesizes a 40-token repeating stream `[0, 1, …, 7, 0, 1, …]`, runs 200
  `train_step` calls drawing fresh random windows via `next_range` + `sample_window`,
  and asserts `final_loss < 0.5 * initial_loss`. This is the first integration test
  in the project that exercises every piece end-to-end with no manual init hacks.

## Build order

1. **`src/rng.rs` scaffolded with `Rng::new` + `Rng::next_f32` stubs and a
   determinism+range test.** Implementation: standard xorshift64. Conceptual
   sticking point was "do I need to keep the original seed separately from the
   evolving state?" — answer: no, the state field can serve as both.

2. **`Rng::next_gaussian` stub + empirical mean/variance test.** Implementation
   is Box-Muller. First attempt had two bugs: (a) `cos(π u2)` instead of
   `cos(2π u2)` — non-uniform angle, breaks the distribution; (b) the function
   computed both `z0` and `z1` but returned neither (didn't compile). Once those
   were fixed, a second design choice: discard `z1` (simple) or cache it for the
   next call (halves per-sample cost). Went with cached via
   `Option<f32>::take()`. A factoring bug — fusing the radius and angle into a
   single `z = sqrt * angle` then taking `cos(z)` and `sin(z)` instead of
   `radius * cos(angle)` and `radius * sin(angle)` — was caught and corrected
   with a hint about treating amplitude and direction as separate factors.

3. **`Tensor::randn` constructor + tensor-level distribution test.** Allocates
   a fresh `Vec<f32>` of the right length, fills via `rng.next_gaussian() * std`.
   The `* std` lives at the call site (caller scales `N(0, 1)` → `N(0, std²)`).

4. **`Tensor::randomize` (in-place variant) added by user.** Different shape
   from the proposed `randn` — mutates `self.data` directly via
   `for x in &mut self.data { *x = rng.next_gaussian() * std; }`. Cleaner fit for
   the `Gpt::randomize_weights` use case where `Gpt::new` has already allocated
   buffers at the correct shapes; the constructor would force re-allocating
   those buffers. Both APIs now coexist; `randomize` is the one in use.

5. **`Gpt::randomize_weights` stub + structural test.** Test asserts (a)
   previously-zero weight matrices become nonzero, (b) every LayerNorm `gamma`
   stays at exactly `1.0`, (c) same seed → identical model. Implementation is a
   linear sweep calling `randomize(0.2, rng)` on every weight matrix; norm
   gammas/betas and FFN biases inherit their identity defaults from
   construction.

6. **`sample_window` stub + three-offset test.** Three offsets (start, middle,
   right edge) check the slice is correct and inclusive of the right end of the
   window. Implementation:
   `make_training_pair(&tokens[offset..offset + context_len + 1])`.

7. **`Rng::next_range(low, high)` stub + range-coverage + determinism test.**
   First attempt had a cast-order bug: `next_f32() as usize * range_size` always
   truncates the float to `0` before the multiply, so every call returned `low`.
   Fix: cast *after* the multiply — `(next_f32() * range_size as f32) as usize`.
   Took a brief detour into modulo-bias-vs-multiply-and-truncate before settling
   on the float route.

8. **Integration test:
   `random_init_plus_windowed_sampling_reduces_loss`.** Composes everything
   above with `train_step` and `cross_entropy`. No new public API. Passed on
   first run.

## Struggles and lessons

- **Box-Muller factoring bug.** Fused `radius` and `angle` into a single
  product `z = sqrt(-2 ln u1) * 2π u2`, then took `cos(z)` and `sin(z)`. The
  formula is `radius · cos(angle)` and `radius · sin(angle)` — the trig only
  applies to the angle. Fix was structural: introduce two `let` bindings for
  `radius` and `angle`, then build `z0` and `z1` as products. **Lesson:** when
  a formula has the shape `A · f(B)`, naming `A` and `B` separately before
  combining prevents accidental fusion. "Fusing the multiply" is a
  surprisingly easy mistake to make when copying from prose into code.

- **Cast-order bug in `next_range`.** Wrote
  `self.next_f32() as usize * range_size`, which casts the float to `usize`
  first (always 0 for any value < 1.0), then multiplies. Result: every call
  returns `low`. The covering test caught it on the first failing assertion.
  Fix: cast *after* the multiply. **Lesson:** when mixing float and integer
  arithmetic, the cast position is load-bearing. Rust's lack of implicit
  widening helps catch *some* of these (you can't accidentally widen a `u8` to
  a `u32`), but float→int casts will silently truncate and there's no compiler
  warning for "you probably wanted this in the other order."

- **Spoiled an implementation in chat.** Wrote "implementation is essentially
  `make_training_pair(&tokens[offset..offset + context_len + 1])`" right after
  scaffolding the stub — handed the user the answer they were supposed to
  write. Got called out and saved a feedback memory. **Lesson:** stub doc
  comments can describe structure ("read N tokens then run them through Y").
  Chat prose should not include the literal call expression.

- **`std = 0.2` vs the standard `std = 0.02`.** GPT-2 uses 0.02 across the
  board. We're using 0.2 (10× larger). At GPT-2 scale, the small init keeps
  activations from compounding through depth; at our scale (1–2 layers, tiny
  `d_model`, no residual scaling tricks), the small init is *too* small —
  signal underflows and training stalls. The larger init trains visibly faster
  on the synthetic stream. Not a principled choice; just what worked. Stage 13
  may want to revisit this once we're training on real text and watching
  generation evolve — if outputs stabilize too quickly into nonsense
  attractors, the init is probably too hot.

## Discussions

- **Why random init at all (the symmetry-breaking story).** A freshly-built
  `Gpt` has all-zero weights everywhere. Forward: zeros propagate through
  every linear layer and produce zero logits. Backward: the gradient w.r.t.
  any weight is `input.T @ d_output`; with `input = 0` everywhere, every
  weight gradient collapses to zero. The model is permanently stuck at the
  origin — "degenerate fixed point" is the formal term. Random init breaks
  the symmetry: every neuron starts at a different point in weight space,
  receives a different gradient signal, and can specialize into a different
  feature detector. Even non-zero *constant* init wouldn't help — every
  neuron in a layer would still compute the same thing and update in
  lockstep, giving you effective width 1 no matter how wide you made it.
  Random init is doing two distinct things at once: providing non-zero
  signal (so gradients flow) *and* breaking inter-neuron symmetry (so they
  can specialize).

- **What randomness quality matters and what doesn't.** For weight init, you
  want three things from a PRNG: deterministic given a seed, approximately
  the right variance, and no obvious correlations between successive samples.
  Even xorshift64 — which would fail rigorous statistical tests like BigCrush
  — easily satisfies all three. Real ML libraries use Mersenne Twister or
  PCG, but for `N(0, 0.02²)` init you'd never measure the difference.
  Quality matters more for: stochastic sampling during long-sequence
  generation (subtle biases compound), Monte Carlo simulations (you're
  literally measuring the distribution), and cryptographic uses (entirely
  different requirement — unpredictability under adversarial inspection).
  None of those apply to us.

- **Why guard `u1` against zero but not `u2`.** Box-Muller computes
  `sqrt(-2 ln(u1)) * cos(2π u2)`. `ln(0) = -∞`, so a zero `u1` poisons the
  sample. `cos` and `sin` are perfectly happy at zero (`cos(0) = 1`,
  `sin(0) = 0`), so `u2` needs no guard. The guard loop on `u1` essentially
  never triggers — `next_f32` returns 0.0 only when the top 24 bits of the
  xorshift state are all zero, roughly a 1-in-16-million event — but the
  math is *guaranteed* sane this way, not just usually sane.

- **Why cache the second Box-Muller sample.** Box-Muller produces two
  independent N(0, 1) samples from one shared `sqrt` and the same pair of
  uniforms. Three options for what to do with `z1`: (A) don't compute it —
  one less `sin` call, simpler code; (B) compute it and discard it —
  strictly worse than A, same useful output, extra wasted work; (C) compute
  it and cache it — halves the per-sample cost amortized over consecutive
  calls. Option C is the only one that makes sense if you're computing both
  anyway. We went with C via `Option<f32>::take()` — the idiomatic Rust
  pattern for "give me the value and atomically clear the slot."

- **Modulo bias vs multiply-and-truncate for integer ranges.** Two common
  ways to map a uniform random source into `[0, n)`. Modulo: take a u64,
  return `state % n`. Problem: unless `n` evenly divides `2^64` (it almost
  never does), the lowest few buckets get one extra possible source value
  each — they're slightly more likely. The bias is negligible for small `n`
  but real for large `n` and adversarial enough to matter in cryptographic
  contexts. Multiply-and-truncate: take a uniform `f32` in `[0, 1)`,
  multiply by `n`, truncate to integer. Has a different (much smaller)
  artifact — at very large `n`, `f32`'s 24-bit precision starts to skip
  values — but no modulo bias. We went with multiply-and-truncate. Either
  is fine for our scale; the float route is conceptually cleaner and reuses
  the `next_f32` primitive we already had.

- **Half-open `[low, high)` interval convention.** All of our range APIs
  (`next_f32`, `next_range`, `sample_window`) follow the half-open
  convention. Reasons: (a) `high - low` is the count, no off-by-one;
  (b) adjacent ranges compose: `[a, b) + [b, c) = [a, c)`, no overlap,
  no gap; (c) it matches Rust slice semantics — `tokens[a..b]` and
  `next_range(a, b)` interoperate without re-thinking the bounds.

- **Why `LayerNorm::gamma = 1` and biases = 0 by default.** Identity init.
  At `gamma = 1, beta = 0`, LayerNorm is just `(x - mean) / std` — pure
  normalization, no learned scale or shift. Biases at zero make the linear
  layer act as a pure rotation/projection. Gradient descent then learns
  whatever non-trivial values these parameters should take, *starting from
  the no-op*. This is universal across modern transformer code and is why
  `Gpt::randomize_weights` doesn't touch them.

## File structure

- **New:** `src/rng.rs` — the entire PRNG + Gaussian + range module.
- **Modified:** `src/lib.rs` — added `pub mod rng;`.
- **Modified:** `src/tensor.rs` — added `Tensor::randn` (constructor) and
  `Tensor::randomize` (in-place); test
  `randn_produces_requested_shape_and_distribution`.
- **Modified:** `src/gpt.rs` — added `Gpt::randomize_weights`; test
  `randomize_weights_breaks_zero_init_and_is_deterministic`.
- **Modified:** `src/training.rs` — added `sample_window`; tests
  `sample_window_extracts_correct_slice_at_offset` and
  `random_init_plus_windowed_sampling_reduces_loss`.

No new binaries this stage. The actual `bin/train.rs` — and the moment we
point all this at `sample.txt` and watch text appear — is Stage 13.
