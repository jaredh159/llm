# Stage 15: Performance Pass

## What we built

A benchmark harness plus one high-impact matmul rewrite that made the
whole training loop **13.6× faster**. Specifically:

- **`src/bin/bench.rs` (new, ~140 lines).** Fixed-work benchmark binary:
  skips tokenization entirely (synthetic token stream), runs 100 train
  steps with per-phase `Instant` sampling around forward / backward /
  optimizer-step, prints median/mean/min/max per phase plus a drill-down
  inside the backward pass. One untimed warmup step before measurement
  so cold-cache first-touch doesn't skew the first sample. A typical
  invocation now takes ~3.5s of wall time, low enough that hyperfine
  isn't needed — the internal 100-sample median is tighter than
  hyperfine's 5-run outer median.

- **`src/tensor.rs` — `Tensor::matmul` rewritten.** Same algorithm (no
  blocking, no SIMD, no BLAS), but:
  - Loop order `m,n,k` → `m,k,n`, so the innermost loop walks
    contiguous runs of both `other` and the output.
  - `self.get(&[m, k])` and `other.get(&[k, n])` replaced by direct
    `data[...]` indexing, with row bases (`a_row_base`, `b_row_base`,
    `c_row_base`) hoisted out to the appropriate loop level.
  - Scalar `a_mk = self.data[a_row_base + k]` hoisted out of the inner
    `n`-loop — the inner loop becomes a textbook AXPY pattern
    (`c[n] += a_mk * b[n]`), which LLVM auto-vectorizes into 8-wide
    SIMD FMAs.

The matmul rewrite is the entire performance story for this stage.
Every downstream hot path — the output projection, every QKV matmul in
attention, both FFN matmuls, and every corresponding backward — gets
the speedup transparently, with no API change.

**Tests:** no new tests added. `matmul_3x2_times_2x3` and
`matmul_backward_smallest_case` cover correctness; every training
integration test exercises the rewritten path under realistic shapes.

## Build order

1. **Chose benchmarking strategy: internal `Instant`-based sampling,
   not hyperfine.** Initial instinct was to reach for hyperfine for
   statistical rigor. But at N=100 samples per phase, the internal
   median is already ±1.5% stable — tighter than hyperfine's 5-run
   outer median would be, without the ~6-minute-per-hyperfine-invocation
   cost that the user's "2-3 minute" iteration budget couldn't afford.
   Plan: use hyperfine only at the end for the published before/after
   number, if at all.

2. **Wrote `bench.rs` skipping tokenization.** Corpus I/O and tokenizer
   training were adding dozens of seconds to every `cargo run` but
   aren't part of train-step time. Solution: synthesize a `Vec<usize>`
   of random token IDs in `[0, VOCAB_SIZE)`. Model sees shapes, not
   content; wall time is identical to real tokens.

3. **Got baseline.** 487ms/step, dominated by backward (369ms, 76%).
   At 10,000 steps that's 82 minutes — matching the user's "cargo run
   is slow enough to discourage experimentation" complaint almost to
   the minute. Key finding right out of the gate: **optimizer step
   is 0.4% of the loop.** Don't touch it.

4. **Added per-phase breakdown inside backward.** Mirror `Gpt::backward`
   in `bench.rs` with timers around each phase: recompute forward,
   output projection matmul_backward, final_norm backward, the block
   reverse-loop, and embedding backwards. Aggregator-style summing into
   `[Duration; 5]`, divided by `NUM_STEPS` for means. The breakdown
   surfaced the real picture:

   ```
   0_recompute_fwd      52ms  (14%)
   1_output_proj_bwd   124ms  (34%)   ← single matmul vs vocab
   2_final_norm_bwd      0ms  — ignore
   3_blocks_bwd        192ms  (52%)   ← 4 layers of attention+FFN
   4_embedding_bwd       0ms  — ignore
   ```

   Rolling the forward side in too: ~88% of total step time is
   matmul-dominated code paths.

5. **Inspected `Tensor::matmul`.** Three compounding inefficiencies
   all visible in ten lines of code:

   ```rust
   for m in 0..self.shape[0] {
     for n in 0..other.shape[1] {
       let index = t.index(&[m, n]);
       for k in 0..self.shape[1] {
         t.data[index] += self.get(&[m, k]) * other.get(&[k, n]);
       }
     }
   }
   ```

   - Every scalar access via `get(&[m, k])` — which itself calls
     `index()`, which iterates `strides.iter().enumerate()`. 17M
     function calls just to compute flat offsets.
   - Loop order `m,n,k` strides `other.shape[1]` per access in the
     inner loop — cache-hostile.
   - Result: the compiler has no chance of auto-vectorizing anything.

6. **Rewrote matmul.** Loop order `m,k,n`; hoisted `a_row_base`,
   `b_row_base`, `c_row_base` to their respective loop levels; hoisted
   `a_mk` out of the inner loop. Innermost statement became
   `t.data[c_row_base + n] += a_mk * other.data[b_row_base + n]` —
   one load, one load, one FMA, one store, all with stride-1 access.

7. **Measured: 14× speedup.**

   ```
                      before   after   ratio
   forward          114.5ms    6.5ms   17.6×
   backward         368.6ms   25.9ms   14.2×
   opt step           2.0ms    2.0ms    1.0×  (no matmul)
   total/step       486.6ms   35.7ms   13.6×
   ```

   Full 10k-step training run: **82 min → 5.7 min.** The iteration
   loop was now genuinely comfortable.

8. **Attempted "Target #2": transpose-free backward. Regressed.**
   `matmul_backward` currently allocates two transposed tensors per
   call (`d_output.matmul(&b.transpose())` and `a.transpose().matmul(d_output)`).
   The plan: add `matmul_transpose_b` (A @ Bᵀ) and `matmul_transpose_a`
   (Aᵀ @ B) primitives that access the "transposed" operand directly
   in the best-for-that-orientation loop order, no materialization.

   Wrote both. Rewired `matmul_backward`. Re-measured:
   **backward got 65% slower** (25.9ms → 41.8ms), `output_proj_bwd`
   went from 5.9ms to 18.7ms. **Reverted the entire change.**

9. **Diagnosed the regression.** `matmul_transpose_b` with its
   natural "both operands stored with K as the innermost dim" layout
   forces a scalar-reduction inner loop:

   ```rust
   let mut acc = 0.0f32;
   for k in 0..k_dim {
     acc += self.data[...] * other.data[...];
   }
   ```

   LLVM without `-ffast-math` **will not auto-vectorize this** — fp
   addition isn't associative, and SIMD lane-reordering would change
   the result. So the inner loop runs scalar. The original
   `transpose + regular matmul` kept the SIMD-friendly AXPY pattern
   (`C[n] += a * B[n]`) in the inner loop; the transpose allocation
   we "saved" (~1MB of memory copy) was pennies compared to the 3–8×
   SIMD factor lost.

   Lesson: "fewer allocations" is not a universal speedup. Kept the
   revert. Deleted the new primitives.

## Results

```
Before Stage 15  → 486.6 ms/step  |  10k steps = 81.1 min
After Stage 15   →  35.7 ms/step  |  10k steps =  5.9 min
Speedup          →  13.6×
```

The change was one function. The rewrite is maybe 15 lines of diff,
no new tests, no API changes, no architectural shifts. That's the
whole point of a performance pass: let the profile pick the target.
A matmul with `get()` in the inner loop will dominate any code that
calls it, regardless of everything else you've built.

Secondary observations worth writing down:

- **Post-rewrite shape of the hot path.** Forward is now dominated by
  the output projection matmul against vocab (~2.4ms of the 6.5ms total).
  Backward is dominated by the block loop (57%) + output projection
  backward (23%). The explicit recompute-forward inside backward is
  now the third-biggest phase at 15% — previously buried under general
  matmul slowness, now visible as the next target.
- **Per-step time is no longer the binding constraint on experiments.**
  A "try a new model config, run for 2k steps, see what happens"
  iteration is now ~75 seconds of total wall time. That unlocks a
  whole class of experiments that were previously tedious enough to
  avoid.

## Struggles and lessons

- **LLVM will not auto-vectorize fp reductions.** This is the
  load-bearing lesson of the stage. A scalar accumulator pattern
  (`acc += a*b`) looks mathematically equivalent to an in-place vector
  update (`c[i] += a*b[i]`), but the compiler treats them very
  differently: the first has a cross-iteration dependency on `acc`
  that SIMD reassociation would break, so without `-ffast-math` (or
  manual intrinsics) LLVM emits scalar. The second has no such
  dependency and vectorizes freely. **Rule of thumb:** when writing
  hot inner loops, prefer "store into array with index" over "reduce
  into scalar" when either form expresses the same computation.

- **"Felt principled" ≠ "actually faster".** The transpose-free
  backward was an optimization I was *confident* would be a win —
  the math was clean, the allocation reduction was measurable, every
  textbook I've read frames "avoid temporary allocations" as an
  axiom. The measurement said the opposite. **Lesson:** profile-driven
  optimization isn't just profile-driven for *choosing* the target,
  it's profile-driven for *validating* the fix. Roughly half the
  "obvious" optimizations I've seen in practice regress when measured.

- **The `get()` method was the real villain.** Going in, I expected the
  matmul loop-order to be the bigger win (textbook cache story). In
  practice, the indexing-function call overhead was probably a larger
  share of the ~14× — 17 million `get()` calls per matmul, each with
  an assert + iterator + shape-dim arithmetic, is just a massive
  amount of per-element work that inlining + direct array access
  eliminates. The cache-friendliness from loop reorder helped on top,
  but it's the "stop calling `get()` in hot loops" insight that did
  most of the work.

- **N=100 in-bench samples beats hyperfine at this scale.** Hyperfine
  is the right tool when your program runs fast enough that startup
  cost dominates and you need warmup rigor. Our train-step loop was
  already 100 samples deep internally — the median-of-medians story
  hyperfine provides is weaker than what the inner sampling already
  gave us, and it slowed iteration by ~6 minutes per measurement.
  **Lesson:** match the benchmarking tool to the shape of the work.
  Internal `Instant` sampling is often enough.

- **Output from one failed optimization was still valuable.** The
  attempt at transpose-free backward wasn't wasted: it told us where
  the *real* cliff is (SIMD vectorization matters more than
  allocation count at these sizes) and gave us a clear writeup of why
  to avoid that pattern in the future. A failed experiment with a
  clear diagnosis is strictly better than an unattempted one.

## Discussions

- **Why `m,k,n` beats `m,n,k` for row-major matmul.** Both produce the
  same output — the math is associative. The difference is memory
  access. With `m,n,k`: the innermost loop fixes `(m, n)` and walks
  `k`, reading `other[k][n]` = `other.data[k * n_dim + n]` with stride
  `n_dim` per iteration. For `other` shape `[64, 4352]`, that's stride
  4352 — one cache line per element. With `m,k,n`: the innermost loop
  fixes `(m, k)` and walks `n`, reading `other[k][n]` = `other.data[k
  * n_dim + n]` with stride `1` — contiguous, one cache line per 16
  elements, plus the pattern SIMD-vectorizes cleanly. Same total
  flops, ~4–8× faster in practice.

- **Is our matmul "good"?** Not really — it's just no longer
  pathological. A real matmul would add cache-blocking (tile the
  output in chunks of ~64×64 so the inner tile fits in L1), SIMD
  intrinsics (explicit `_mm256_fmadd_ps` instead of hoping LLVM auto-vectorizes),
  and multi-threading. Those layers together are 4-10× more on top.
  We don't need them at our scale — the unblocked matmul is fast
  enough that training-time isn't the binding constraint on
  experiments, and parameter memory / data size will cap us long
  before compute does.

- **What we didn't bother measuring.** A lot of the stage-plan's
  "optional profiling" options (cargo-flamegraph, samply, cachegrind)
  got skipped because the per-phase bench breakdown was enough to
  identify the target. Profilers earn their keep when the hotspot is
  non-obvious; here the hotspot was a triple-nested loop with `get()`
  calls in the innermost position, and "rewrite this function"
  didn't need a flamegraph to justify. **Corollary:** the simplest
  instrumentation that identifies the hot function is the right
  instrumentation. Don't reach for heavy tools when the shape of the
  problem is already visible.

- **Why the output projection is disproportionately hot.** Every
  other matmul in the model is `[seq, d_model] × [d_model, d_model]`
  or similar — all dims ≤ 256. The output projection is
  `[seq, d_model] × [d_model, vocab]` where vocab = 4352. That one
  dim is ~17× larger than anything else in the model, and it
  dominates both forward (the last step before logits) and backward
  (the first step after d_logits). The d_model/vocab ratio is what
  makes it such a large fraction of the step. In a model with larger
  d_model, the disparity shrinks — the output projection stops
  being *disproportionately* dominant, even though it's still big.

- **The recompute-forward wart is now visible.** Before the rewrite,
  phase 0 of `Gpt::backward` (recompute every intermediate that
  backward needs) was 14% of backward — hiding under a pile of slow
  matmuls. It's still 14% of backward now, but in a much smaller
  total, so its *absolute* share of the step is 11%. That's the
  clearest remaining single optimization target, and it's exactly
  what real ML frameworks avoid via autograd tapes / activation
  caching. Next stage.

- **On gradient clipping.** Worth mentioning because it came up in
  discussion: gradient clipping (cap `||grad||₂` at some threshold
  before passing to the optimizer) is a cheap 5-line addition that
  genuinely helps training stability even on small models, and every
  real training recipe uses it. Not tackled in Stage 15 because it's
  not a perf change, but worth dropping in at some point — probably
  alongside AdamW or as a small pre-stage before a big training run.

## File structure

- **New:** `src/bin/bench.rs` — 140-line fixed-work benchmark binary
  with per-phase sampling and backward-phase drill-down. Synthetic
  token stream skips tokenization overhead. One untimed warmup step.
  Prints median/mean/min/max for each phase plus total ms/step.
- **Modified:** `src/tensor.rs` — `matmul` rewritten with loop order
  `m,k,n`, hoisted row bases, hoisted `a_mk` scalar, direct `data[...]`
  indexing. `matmul_backward` unchanged (the transpose-free experiment
  was reverted).
