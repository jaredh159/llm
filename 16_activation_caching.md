# Stage 16: Activation Caching

## What we built

Replaced the "recompute the whole forward pass at the top of backward"
pattern with proper **activation caching**: every component's `forward`
now returns `(output, *Cache)`, every `backward` consumes `&*Cache`
(plus, where genuinely needed, the original input). The result is the
gradient-tape pattern that PyTorch / JAX / TensorFlow build into their
autograd machinery — assembled by hand, six caches deep.

- **One `*Cache` struct per leaf component**: `EmbeddingCache`,
  `LayerNormCache`, `AttentionCache` (per-head) +
  `MultiHeadAttentionCache`, `FfnCache`, `TransformerBlockCache`,
  `GptCache`. Each one names exactly what its `backward` reads — no
  "everything we computed in forward" grab bags.

- **Composition matches the call graph.** `TransformerBlockCache`
  bundles the four sub-component caches plus two leaf intermediates
  (`norm1_out`, `norm2_out`) that MHA's and FFN's backwards consume as
  the input side of their weight-grad matmuls. `GptCache` does the same
  one level up: `Vec<TransformerBlockCache>` plus the top-level leaves
  (`normalized` for the output projection's `matmul_backward`, the two
  embedding caches, the final `LayerNormCache`).

- **Aggressive backward-signature cleanup.** With the cache in place,
  the dead `input: &Tensor` arguments came out of `LayerNorm::backward`
  and `TransformerBlock::backward` (LN is fully cache-driven; the block
  was only forwarding `input` into LN backwards that ignored it).
  `MultiHeadAttention::backward` and `FeedForward::backward` kept their
  `input` arg — those genuinely consume it for `d_W = input^T @ d_*`.

- **Two backward implementations in the bench**. `bench.rs` now runs
  both the cached (stage-16) backward and the legacy (recompute)
  backward against the same forward, with per-phase `Instant` timers
  around each, for direct A/B measurement of the win.

**Tests added/changed:** one "forward returns cache" test and one
"backward reads cache, not recomputed input" test per leaf component
(7 total), each driving the swap one increment at a time. The
"bogus input + real cache" pattern was the load-bearing trick — call
`backward` with a real cache built from `real_input` but pass
`bogus_input` (same shape, wildly different values) and assert that the
cache-driven gradients still match the reference. If `backward` ever
recomputes anything from `input`, this test fails. Existing
finite-difference gradient checks (the capstone
`gpt_backward_e2e_gradient_check`) acted as the second line of defense
— if any cache was wired into the wrong call site, end-to-end grads
diverged.

## Build order

1. **Picked a leaf-up traversal**: `Embedding` → `LayerNorm` →
   `Attention` → `FeedForward` → `TransformerBlock` → `Gpt`. Each leaf
   is self-contained, so the cache design at one level only depends on
   what's already been done. Top-down would have meant constantly
   editing parent caches as we discovered what their children stash.

2. **Per leaf, the same two-increment dance:**
   - **Inc 1 ("forward returns cache").** Add an empty `*Cache` struct
     and change the `forward` signature from `T → U` to
     `T → (U, *Cache)`. A trivial smoke test (`*_forward_returns_cache`)
     made sure the new shape compiled and the cache fields got
     populated.
   - **Inc 2 ("backward reads cache").** Change the `backward`
     signature to take `&*Cache`. Delete the recompute block.
     Drove with the bogus-input test: real cache built from
     `real_input`, but `bogus_input` (same shape, dramatically
     different values) passed to `backward`. Reference gradients (real
     input + real cache) and actual gradients (bogus input + real
     cache) had to match exactly for any gradient that's supposed to
     be cache-driven. Anything still differing meant `backward` was
     reading `input` for something it should have read from cache.

3. **At each leaf, identified which gradients are cache-driven vs
   input-driven.** Not every gradient is the same:
   - **`d_input` from a leaf**: usually flows through the cache's
     stored intermediates (e.g. softmax probs, x̂) plus `d_output`.
     Always cache-driven after the swap.
   - **`d_W` for any matmul'd weight**: requires the operand on the
     input side of the matmul, e.g. `d_W_q = input^T @ d_Q`. If
     `input` here came from the cache (because the layer above
     stashed it for us, like `cache.norm1_out` for MHA), then
     cache-driven. If `input` is still being passed in as an arg,
     then input-driven.

   This is what tells you which entries to assert in the bogus-input
   test, and which to leave alone.

4. **At the block level, decided what the block cache stashes.** The
   block has no leaf intermediates of its own — every forward
   intermediate already lives inside one of the four sub-component
   caches. The exception: `norm1_out` and `norm2_out` are read as
   `input^T` in MHA backward and FFN backward respectively. They
   *could* be recomputed from `input`, but doing so would defeat the
   whole stage. So they get cached too.

5. **At the GPT level, decided what's cached vs derivable.**
   `GptCache` ended up with five fields: the four sub-caches plus
   `normalized` (input to the output-projection matmul, needed for
   `d_output_proj = normalized^T @ d_logits`). Notably **not** cached:
   `block_inputs[i]` and `x_final`, because their only downstream use
   was `LayerNorm::backward(input, ...)` calls that don't actually
   read `input`. We exploited the dead-input fact and skipped caching
   those tensors.

6. **Updated every call site.** `forward` now returns a tuple, so
   callers everywhere — tests, bench, training loop, optimizer tests —
   needed `let (logits, _) = ...` (or `let (logits, cache) = ...` when
   the call was followed by a backward). 9 sites in `gpt.rs` tests,
   3 in `optimizer.rs` tests, 2 in `training.rs`, the bench main loop.
   Mechanical.

7. **Aggressive cleanup pass.** With the cache wiring stable, dropped
   the now-dead `input: &Tensor` parameters from backward signatures
   where the body never read them. LN backward and TransformerBlock
   backward both shrank by one parameter. MHA and FFN backwards kept
   theirs — `d_W_q = input^T @ d_Q` is real, not dead.

8. **Built the A/B bench.** Kept the legacy recompute-style backward
   alongside the new cached one, gave each its own phase-timing array,
   ran NUM_STEPS iterations of each per step. The bench prints both
   breakdowns plus the speedup ratio.

## Results

```
                        before (recompute)   after (cached)   delta
backward (total)              21.01 ms          14.21 ms      −6.80 ms · 1.48×
  Phase 0: recompute fwd       3.82 ms (18%)     gone          −3.82 ms
  Phase 1: output_proj_bwd     5.74 ms (27%)     5.66 ms       flat
  Phase 2: final_norm_bwd      0.02 ms ( 0%)     0.02 ms       flat
  Phase 3: blocks_bwd         11.15 ms (53%)     7.44 ms       −3.71 ms
  Phase 4: embedding_bwd       0.09 ms ( 0%)     0.09 ms       flat
total step                    ~28 ms           ~22.3 ms        ~25% off the wall
```

CLAUDE.md predicted ~20% backward speedup ("~10% from the visible
top-level recompute, probably ~10% more hidden in-component recompute").
The measured win was 32% off backward, ~25% off total step. The headline
beat the prediction because the in-component recompute (Phase 3's drop
from 11.15 → 7.44 ms) was bigger than the visible top-level recompute
(Phase 0). Attention's per-head softmax recompute is more expensive than
re-running an embedding lookup or two LayerNorms.

A 1-hour training run is now a 45-minute one. More importantly: the
educational payoff was understanding gradient tapes from the ground up
— every cache field carries its own little story about what backward
genuinely needs vs what it was lazily recomputing.

## Struggles and lessons

- **The "live vs dead input" distinction is real and asymmetric.**
  Going in, my mental model was "after caching, every `backward` is
  fully cache-driven and the `input` arg becomes useless everywhere."
  Wrong. LayerNorm's backward genuinely doesn't need its input
  (everything it cares about is already in `x_hat` and `stddevs`). But
  MHA and FFN backwards consume `input` for the *weight* gradients —
  `d_W = input^T @ d_*` — which can't be derived from anything else
  the cache might reasonably hold. The cleanup pass dropped `input`
  from LN and TransformerBlock signatures (where it was being
  forwarded into LN backwards purely for ceremony), but kept it on
  MHA and FFN. **Lesson:** dead args are a real signal worth chasing,
  but "all backwards are cache-only" is a tempting overgeneralization.
  Live args should stay live.

- **`norm1_out` and `norm2_out` weren't obvious until I asked the
  right question.** When designing `TransformerBlockCache`, the
  initial sketch was just "bundle the four sub-component caches."
  That works for the LN backwards (they're cache-only). But MHA and
  FFN need their *input* tensors for weight grads, and inside the
  block those inputs are `norm1_out` and `norm2_out` — which weren't
  in any sub-component cache. Either we cache them or we recompute
  them from `input`, which defeats the stage. So they joined
  `TransformerBlockCache` as leaf fields. **Lesson:** before any
  cache design, walk the call graph one level deeper than you think
  you need. The sub-component cache covers the sub-component's
  *internal* recompute; it doesn't cover anything the parent uses to
  *call* the sub-component.

- **The bogus-input test was the magic ingredient.** Without it, you
  can't tell "backward correctly reads from the cache" apart from
  "backward correctly recomputes from input that happens to match the
  cache." Every existing gradient-check test was satisfied by either
  implementation, because both produced the same numbers when the
  cache was consistent with the input. The bogus-input pattern (real
  cache + nonsense input + assert grads still match the reference)
  was the *only* test shape that distinguished the two. **Lesson:**
  when a refactor's whole point is "stop using X," design a test that
  fails if X is still being read. Equivalence-under-consistent-state
  isn't enough.

- **Increments-of-two beat increments-of-one for this kind of swap.**
  Each leaf got two tests: forward-returns-cache and
  backward-reads-cache. Trying to compress them into one test would
  have meant forward and backward changing in the same step, which
  makes "what broke?" much harder to answer when it breaks. With two
  increments, every red test pointed at exactly one site of work.
  The whole stage was ~14 increments (2 per leaf, plus a couple of
  call-site updates and the cleanup pass), and every one had a
  single clear target. **Lesson:** when a refactor splits along a
  natural before/after seam (here: forward/backward), let the test
  shapes mirror that seam.

- **The capstone `gpt_backward_e2e_gradient_check` paid for itself
  again.** The new bogus-input tests were enough to prove "backward
  reads from cache." But "the cache was *correctly populated*" needed
  a different test — one that compares analytic backward against
  finite-difference forward. That's exactly what the existing
  capstone does, end-to-end across every parameter in the model. It
  passed continuously through the entire stage 16 swap, which meant
  zero possibility that some cache field was getting populated with
  the wrong value. **Lesson:** the capstone tests from earlier stages
  are the cheapest insurance you'll ever buy for a refactor that
  touches everything.

- **Bench-with-A/B is so much better than bench-then-compare-to-memory.**
  My initial plan was "swap everything, then run the bench, then
  remember roughly what the numbers used to be." Bad plan. Instead I
  kept the legacy backward function alongside the cached one and
  measured both in the same run. The output prints both breakdowns
  and a speedup ratio, no memory required. **Lesson:** when measuring
  a refactor's perf impact, keep both versions running side-by-side
  long enough to print the comparison once. Then delete the legacy.

## Discussions

- **Why `Vec<TransformerBlockCache>` instead of a single global cache?**
  Each block produces a fresh activation set; per-block caching means
  the `Vec` grows to `num_layers` entries, each ~`O(seq_len × d_model)`
  in tensors. At our scale (d_model=64, seq_len=64, layers=4) that's
  ~64KB per block × 4 = ~256KB, plus the q/k/v/softmax in each MHA
  cache. A real production model with d_model=12288 and 96 layers
  would be ~hundreds of MB of activations per forward, which is why
  *gradient checkpointing* (recompute some intermediates to save
  memory) becomes a real consideration at that scale. We're nowhere
  near that pressure, so we cache everything and pay the speedup.

- **`EmbeddingCache` is what a cache looks like at the simplest leaf.**
  Embedding's forward is just a row lookup — there's no real
  computation to stash. So `EmbeddingCache` ends up holding just
  `token_ids: Vec<usize>` (which `backward` needs to know *which* rows
  to scatter `d_output` into). After the swap, `backward` reads
  `cache.token_ids` directly, which means the `token_ids: &[usize]`
  arg it still takes is dead in body, kept only because we haven't
  done the wider "drop dead args" cleanup pass on embedding yet.
  **Worth knowing:** not every cache holds heavy activation tensors.
  Some hold the bookkeeping that drove the forward (here: the
  index list), and that's enough.

- **Why the cache fields ended up `pub` on `GptCache`.** Initially
  they were private — the cache was constructed inside `Gpt::forward`
  and consumed inside `Gpt::backward`, both in the same module. But
  `bin/bench.rs` lives in a different module and needed to read
  `cache.normalized`, `cache.block_caches[i]`, etc. for its
  per-phase timing harness. Two options: add accessor methods (e.g.
  `cache.normalized() -> &Tensor`), or just `pub` the fields. We
  picked `pub`. The cache is data, not behavior; locking it behind
  accessors would be ceremony. (If we ever ship this as a library,
  we'd reconsider — but it's a learning project, not an API.)

- **What about gradient checkpointing?** The opposite tradeoff: instead
  of caching every activation, *delete* most of them and recompute
  on demand during backward. Trades wall time (more recompute) for
  memory (less cache). Real frameworks let you toggle it
  per-block via `torch.utils.checkpoint`. Not relevant for us at our
  current scale, but worth understanding the design space: stage 16
  picked the "all cache, no recompute" extreme. The middle ground is
  what production ML frameworks ship.

- **Why no `MultiHeadAttentionCache` got an `input` field.** During
  the cleanup pass, I considered adding `input: Tensor` to MHA's
  cache so `MHA::backward` could drop its `input` arg. Decided
  against it. The argument-passing form (`MHA::backward(input,
  d_output, cache)`) makes the data flow explicit at the call site:
  *you can see* that the input came from the parent's cache. If we
  hid `input` inside `MultiHeadAttentionCache.input`, the call site
  would just be `MHA::backward(d_output, cache)`, and the fact that
  the input is being threaded through would be invisible. **Lesson:**
  when there's a choice between making data flow explicit (via an
  argument) vs making it tidy (via a cache field), prefer explicit
  for things the caller meaningfully chose. Cache fields should be
  for "stash from forward, read in backward, never see in between."

- **What's still recomputed?** Two minor things, neither worth
  caching: the `positions: Vec<usize> = (0..token_ids.len()).collect()`
  in `Gpt::backward` (a free `Vec` of small integers) and the
  per-block `add_backward(d_output)` calls (return-value clones, not
  recomputed forward state). Phase 4's 0.09ms tells the story: after
  caching, the embedding-sum decompose + table scatters are basically
  free.

- **Stage 17 setup.** Now that backward is cache-driven and matmul is
  fast, the remaining bottleneck inside `blocks_bwd` is genuinely the
  matmul-heavy parts of MHA and FFN backwards — not recomputation,
  just real arithmetic. There's no easy 30%-off optimization left
  without going to BLAS or SIMD intrinsics, both of which are out
  of scope. Stage 17 (checkpointing) is the next natural step:
  long-running training is now affordable, but we still can't
  pause/resume cleanly without losing optimizer state.

## File structure

- **Modified:** `src/embedding.rs` — `EmbeddingCache` struct;
  `Embedding::forward` returns tuple; `Embedding::backward` takes
  `&EmbeddingCache`. Two new tests.
- **Modified:** `src/layer_norm.rs` — `LayerNormCache { stddevs, x_hat }`;
  `LayerNorm::forward` returns tuple; `LayerNorm::backward` takes
  `&LayerNormCache`, dropped the now-dead `input` parameter. Two new
  tests; existing gradient-check tests updated to destructure tuples.
- **Modified:** `src/attention.rs` — `AttentionCache { weights }`
  per-head, `MultiHeadAttentionCache { q, k, v, head_caches, out_concat }`
  multi-head. Both `attention()` and `MultiHeadAttention::forward`
  return tuples; both `*_backward` functions take their respective
  caches. `MultiHeadAttention::backward` kept its `input: &Tensor`
  parameter (genuinely needed for `d_W_*`). Four new tests.
- **Modified:** `src/ffn.rs` — `FfnCache { pre_act, act }`;
  `FeedForward::forward` returns tuple; `FeedForward::backward`
  takes `&FfnCache` and kept its `input` parameter. Two new tests.
- **Modified:** `src/transformer_block.rs` — `TransformerBlockCache`
  bundling the four sub-caches plus `norm1_out`, `norm2_out`.
  `TransformerBlock::forward` returns tuple; `TransformerBlock::backward`
  takes `&TransformerBlockCache`, dropped the now-dead `input`
  parameter. Two new tests.
- **Modified:** `src/gpt.rs` — `GptCache` (top-level; pub fields for
  bench access). `Gpt::forward` returns tuple; `Gpt::backward` takes
  `&GptCache`. The recompute-everything block at the top of backward
  is gone. Two new tests; 9 existing test sites updated to thread
  cache; `gpt_backward_e2e_gradient_check` validated end-to-end.
- **Modified:** `src/optimizer.rs`, `src/training.rs`, `src/bin/bench.rs`,
  `src/bin/train.rs` (if relevant) — call-site updates for the new
  forward/backward signatures.
- **Modified:** `src/bin/bench.rs` — A/B harness with both the cached
  (stage-16) and legacy (recompute) backwards measured side-by-side,
  plus speedup ratio printed at end.
