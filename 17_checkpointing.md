# Stage 17: Checkpointing (+ Gradient Clipping)

## What we built

Two things, bundled because the second was a five-line warm-up for the
first.

### Gradient clipping (sub-stage)

`clip_grad_norm(grads: &mut GptGrads, max_norm: f32) -> f32` in
`optimizer.rs`. Computes the global L2 norm `√(Σ gᵢ²)` across every
parameter gradient in the tree, and if it exceeds `max_norm`, scales
every tensor in place by `max_norm / total_norm`. Returns the *pre-clip*
norm so callers can log it as a training-instability diagnostic.

- **Global, not per-tensor.** A single scale factor preserves the
  gradient's direction; per-tensor clipping would rotate it.
- **Skips `TransformerBlockGrads.d_input`** — that's a backward-pass
  intermediate, not a parameter gradient. Including it in the norm would
  inflate the total relative to what Adam actually applies and cause
  parameters to be scaled more aggressively than `max_norm` warrants.
- **Walks exactly the same tensor set as `Adam::step`.** Three places in
  the codebase now enumerate this set (`zeros_for_adam`, `Adam::step`,
  `clip_grad_norm`) — flagged as future cleanup but not addressed here.

Wired into `train_step_adam` between `model.backward(...)` and
`adam.step(...)` via a new `max_grad_norm: f32` parameter. `bin/train.rs`
passes `1.0` (standard transformer threshold). `f32::INFINITY` disables
clipping entirely — used by the resume integration test below where both
runs need identical (no-clip) behavior.

**Tests:** `clip_grad_norm_scales_when_total_norm_exceeds_threshold` and
`clip_grad_norm_is_noop_when_total_norm_under_threshold`. Both plant
`3.0` and `4.0` in tensors on opposite ends of the `GptGrads` tree
(`d_token_emb_weight` and `block_grads[0].d_w_q`) so a clip that walks
only part of the tree fails loudly. Norm = 5.0 by hand; clip-to-1.0
scales to (0.6, 0.8); clip-to-10.0 leaves (3.0, 4.0) untouched. The
no-op test additionally checks that the *returned* norm is still the
real pre-clip value, not `min(real, max)` — that's the easy bug.

### Checkpointing (main stage)

New `src/checkpoint.rs` with three things:

- **`Checkpoint`** struct with three pub fields: `model: Gpt`,
  `adam: Adam`, `tokenizer: Tokenizer`. No separate `step` counter —
  `adam.t` is the source of truth for "how many optimizer steps have
  been applied," which is exactly what `lr_schedule` consumes on resume.
- **`save(path, &Checkpoint) -> Result<()>`** — wraps `File::create` in
  a `BufWriter` and hands it to `bincode::serialize_into`. Bincode 1.x's
  simplest API; ~3 lines of body.
- **`load(path) -> Result<Checkpoint>`** — symmetric: `BufReader` +
  `bincode::deserialize_from`.

Backed by `serde` + `bincode 1.x` (newly added to `Cargo.toml`). f32s
round-trip bit-exactly through bincode, which is the hard requirement
for the bit-for-bit resume integration test.

`Result<T>` is a module-level alias for
`std::result::Result<T, Box<dyn std::error::Error>>` — `?` propagates
both `std::io::Error` (filesystem) and `bincode::Error` (serialization)
without forcing a custom error enum on what's fundamentally application
glue code.

`#[derive(Serialize, Deserialize)]` cascaded across the type graph:
`Tensor`, `Embedding`, `LayerNorm`, `MultiHeadAttention`, `FeedForward`,
`TransformerBlock`, `Gpt`, `TransformerBlockGrads`, `GptGrads`, `Adam`,
`Tokenizer`. All trivial (everything's `Vec`s and primitives + one
`HashMap` inside `Tokenizer`).

**Tests:** two, in increasing strength.

1. `checkpoint_round_trips_through_save_and_load` — build a Checkpoint
   with non-zero values planted across model weights, Adam state
   (`t = 42`, `lr = 7e-4`, seeded `m`/`v`), and tokenizer; save to
   `temp_dir`; load; assert each planted field is bit-identical.
   Compares specific fields rather than serializing both checkpoints
   and comparing bytes — `Tokenizer.index` is a `HashMap` and bincode
   serializes HashMaps in iteration order, which is randomized per
   process. Two consecutive `bincode::serialize` calls on the same
   HashMap produce different bytes.

2. `resume_after_checkpoint_matches_continuous_training_bit_for_bit` —
   the integration test that justifies the stage. Two parallel runs
   from the same deterministic init: Run A trains continuously for
   6 steps; Run B trains 3, saves, loads, trains 3 more. Final
   serialized states must be byte-identical. `Gpt` and `Adam` contain
   only `Vec`s and primitives (no HashMap), so a `bincode::serialize`
   byte comparison is a complete equality check — one assertion covers
   every parameter and every Adam moment buffer.

## Build order

1. **Gradient clipping first.** The public API (`clip_grad_norm`) is
   five lines; the implementation walks `GptGrads` once for the squared
   sum, then once more (conditionally) for the in-place scale. Two
   unit tests, then wire into `train_step_adam` via a new
   `max_grad_norm` parameter, then update `bin/train.rs` to pass `1.0`.
   Done in one sitting.

2. **Checkpointing setup decisions before any code.** Talked through
   the format choice: hand-rolled binary vs serde+JSON vs serde+bincode.
   Picked bincode (option 2) because (a) JSON's decimal float
   round-trip isn't guaranteed bit-exact, which would break the
   integration test, and (b) hand-rolling adds work that doesn't teach
   anything LLM-related. The "no external libraries" rule got narrowed
   to "nothing ML-related" — utility crates for non-ML plumbing are
   fine. CLAUDE.md updated.

3. **Aggregate state into `Checkpoint`.** Initial sketch had four
   fields: `model`, `adam`, `tokenizer`, `step: usize`. Critique caught
   that `step` is redundant with `adam.t` — they're parallel counters
   that differ by exactly one (Adam increments before applying the
   update). Dropped `step`; `adam.t` is now the single source of truth.
   Field visibility flipped from private to `pub` — `Checkpoint` is a
   data bag consumed from `bin/train.rs` (different module), and
   accessor ceremony wasn't worth it for a learning project.

4. **Cascade `#[derive(Serialize, Deserialize)]`.** Mechanical pass
   through every struct in the type graph. Caught the `FfnCache` /
   `GptCache` exemption naturally — those are forward-pass caches, not
   parameters, so they don't appear in `Checkpoint` and don't need
   derives.

5. **Implement save/load.** Three lines each, plus a `Result<T>` alias
   so `?` works across `io::Error` and `bincode::Error`. Initial draft
   used `std::io::Result` — caught immediately as wrong (bincode errors
   wouldn't `?`-propagate), swapped to `Box<dyn Error>` via the alias.
   `BufWriter`/`BufReader` added on the second pass — bincode does
   many small writes (4 bytes per f32, 8 per `Vec` length), so
   unbuffered I/O would have meant millions of syscalls per checkpoint.

6. **Round-trip test.** Plant non-zero state, save, load, compare
   specific fields. Discovered the HashMap-order gotcha while
   considering the obvious "compare bincode bytes" approach — would
   have been flaky exactly when something interesting changed about
   the tokenizer. Comment in the test names the gotcha so future-me
   doesn't try the byte-comparison shortcut.

7. **Bit-for-bit resume test.** The real correctness check. Run A vs
   Run B with a save/load in the middle of B. The byte-comparison
   shortcut *does* work here because `Gpt` and `Adam` are HashMap-free.
   This test is the only one that catches "forgot to save `Adam.t`" or
   "forgot to save `m`" — the round-trip test alone would let those
   pass since the rest of `Adam` round-trips fine, but the next
   training step in the resumed run would silently diverge from the
   continuous one.

## Struggles and lessons

- **`std::io::Result<T>` was the wrong return type and I shipped it.**
  My initial scaffold used `io::Result` for `save` and `load`. The user
  caught it: bincode's errors aren't `io::Error`, so `?`-propagating
  bincode failures wouldn't compile. Fixed with a `Box<dyn Error>`
  alias. **Lesson:** when a function calls into two libraries with
  unrelated error types, the return type has to absorb both — defaulting
  to one of them just because the *first* `?` happens to be I/O is a
  sloppy reflex. Either a custom error enum (for libraries) or
  `Box<dyn Error>` (for application glue) is the actual right choice.
  And I do mean *initial reflex* — the moment I saw the second `?`
  would be on a bincode call, the type should have updated. It didn't.

- **HashMap iteration order made the obvious test wrong.** The
  cleanest possible round-trip test is "serialize both checkpoints,
  compare bytes" — one assertion, complete coverage, no field-by-field
  enumeration. Doesn't work with `HashMap` in the type graph: bincode
  serializes HashMaps in their iteration order, and HashMap iteration
  order is randomized per process via the default `RandomState`. Two
  consecutive serializations of equivalent HashMaps produce different
  byte sequences. Caught this *before* writing the flaky test, by
  thinking through what bincode does with each container type. The
  resume test sidesteps it entirely by comparing only `(model, adam)`
  — both of which are HashMap-free — and not the tokenizer (which
  doesn't change during training anyway). **Lesson:** before reaching
  for `bincode::serialize(&a) == bincode::serialize(&b)` as an equality
  check, audit the type graph for non-deterministic containers.
  HashMap is the obvious one; HashSet, FloatOrd in some sort orders,
  and anything with iteration-order-dependent serialization are
  others.

- **"Step counter redundancy" is a real failure-mode trap.** The
  initial `Checkpoint` sketch had both `step: usize` and (implicitly,
  through `adam`) `adam.t`. Dropping `step` was a one-character change
  but the value isn't byte savings — it's eliminating a class of bug
  where the two counters drift. The training loop already uses
  `lr_schedule(step, ...)` where `step` is the loop variable, but
  `step` and `adam.t` track the same quantity (number of optimizer
  steps applied), offset by zero or one depending on when you sample.
  Two sources of truth → guaranteed silent desync once anything in the
  schedule wiring changes. **Lesson:** when picking what to save, prefer
  *one* canonical source for any given quantity. If two fields can
  drift, they will, and the resulting bug will be subtle (LR slightly
  off after resume) rather than loud.

- **The bit-for-bit resume test is doing all the work.** The
  round-trip test compiles a lot of `Serialize`/`Deserialize` derives
  and proves that planted state survives the trip — but it can't catch
  "we saved everything *except* one of Adam's moment buffers." If `m`
  doesn't round-trip, the resume diverges from continuous training
  within one step (Adam's first post-load update reads zero `m` instead
  of the saved value, applies a much larger nudge, and from there the
  weights drift). The round-trip test would pass; the resume test
  would catch it. **Lesson:** "did the data survive the trip" and
  "is the resumed system equivalent to the un-paused system" are
  different questions with different tests. Don't conflate them.

## Discussions

- **Why bincode over JSON.** JSON serializes f32 as decimal text; the
  decimal → binary → decimal round-trip isn't guaranteed bit-exact for
  every f32. Most values survive, but the bit-for-bit resume test is
  exactly the test that flakes when ~0.0001% of values don't. Plus
  JSON inflates a 10MB model to 30–50MB on disk — fine at our scale,
  but JSON is a poor choice for dense float arrays in general. Bincode
  is binary, exact, and one-line per direction. **Trade-off:** lose
  human-readability of checkpoints. Fine — there's no debugging
  workflow that involves reading raw weights as ASCII.

- **Why no atomic-rename pattern (`write to .tmp, then rename`).**
  Real-world checkpointing wants this: rename is atomic on POSIX, so
  a kill -9 mid-save can't leave a half-written file that `load` then
  fails to deserialize. We skipped it because (a) checkpoint runs
  take seconds and the kill-9 window is small, and (b) it's mechanical
  to add later if it bites. Same logic for `file.sync_all()` — if the
  OS or machine crashes between `save` returning and dirty pages
  flushing, the file could be lost. Acceptable for a learning project.

- **Why no version field.** Bincode has no schema versioning by
  default — change a field, every old checkpoint becomes unloadable.
  Adding a `version: u32` field at the top of `Checkpoint` and
  matching on it in `load` is the standard pattern. We deferred it: at
  this stage, no checkpoints exist yet, so there's nothing to be
  backward-compatible *with*. The day the `Checkpoint` struct changes
  shape, the fix is to bump a version constant and add a migration
  branch. Not before.

- **Why `Box<dyn Error>` instead of a custom error enum.** Custom
  enums are the right move for *library* code where callers need to
  pattern-match on error variants. For application glue like save/load
  in a learning project, `Box<dyn Error>` lets `?` propagate anything
  with zero ceremony, and the loss is just "callers can't pattern-
  match on which variant" — which we wouldn't do anyway, since the
  remediation for both io errors and bincode errors is the same
  ("file is gone or corrupted, give up and start fresh"). The alias
  in `checkpoint.rs` is a single line and gives one place to swap in
  a real error enum the day the cost of `dyn Error` ever matters.

- **Why save the tokenizer.** It doesn't change during training, so
  technically you could save the model + optimizer alone and reload
  the tokenizer separately. Including it in the checkpoint makes the
  file *self-contained*: hand someone one `.bin` and they can decode
  text, generate samples, and continue training without needing
  whatever vocab file was floating around in your build dir. The
  tokenizer is small (a vocab of byte sequences plus a merges list)
  so the size cost is irrelevant.

- **Why `f32::INFINITY` as the "disable clipping" sentinel.** Two
  alternatives considered: `Option<f32>` (with `None` meaning
  disabled) and a separate `train_step_adam_clipped` function. Both
  are more verbose than the sentinel for what amounts to a one-line
  comparison. `f32::INFINITY > total_norm` is always `false` for any
  finite `total_norm`, so the disable case flows naturally through
  the existing `if total_norm > max_norm` guard — no extra branch.
  The cost is that callers have to pass *something* even when they
  don't want clipping, but that's a feature: the choice is explicit
  at the call site, not hidden behind a default.

- **Why three places enumerate the parameter set.** `zeros_for_adam`,
  `Adam::step`, and `clip_grad_norm` all walk the same set of
  parameter tensors (token_emb, pos_emb, every block's 12 tensors,
  output_proj, final_norm). Each docstring warns that the others
  must stay in sync. The codebase-correct fix is a
  `GptGrads::iter_params(&self) -> impl Iterator<Item = &Tensor>` and
  matching `_mut` variant, collapsing all three into one walk. Not
  done in this stage because the refactor touches all three call
  sites and `Adam::step`'s body is by far the largest of them
  (~140 lines of `adam_step` calls). Worth doing before adding any
  more parameters; until then the docstring warning is the
  compile-time-equivalent.

## File structure

- **New:** `src/checkpoint.rs` — `Checkpoint` struct, `save`, `load`,
  `Result<T>` alias, two tests (round-trip and bit-for-bit resume).
- **Modified:** `src/lib.rs` — added `pub mod checkpoint;`.
- **Modified:** `src/optimizer.rs` — added `clip_grad_norm` plus its
  two unit tests; added `serde::Serialize`/`Deserialize` to `Adam`.
- **Modified:** `src/training.rs` — `train_step_adam` gained a
  `max_grad_norm: f32` parameter; clip is called between `backward`
  and `adam.step`; `let grads` became `let mut grads`.
- **Modified:** `src/bin/train.rs` — passes `1.0` as the new clip
  threshold.
- **Modified:** `src/tensor.rs`, `src/embedding.rs`, `src/layer_norm.rs`,
  `src/attention.rs`, `src/ffn.rs`, `src/transformer_block.rs`,
  `src/gpt.rs`, `src/tokenizer.rs` — added
  `#[derive(serde::Serialize, serde::Deserialize)]` to each public
  parameter-bearing struct (`Tensor`, `Embedding`, `LayerNorm`,
  `MultiHeadAttention`, `FeedForward`, `TransformerBlock`, `Gpt`,
  `TransformerBlockGrads`, `GptGrads`, `Tokenizer`). Forward-pass
  caches (`FfnCache`, `GptCache`, etc.) deliberately skipped — they're
  not in the checkpoint.
- **Modified:** `Cargo.toml` — added `serde = { version = "1",
  features = ["derive"] }` and `bincode = "1"`.
- **Modified:** `CLAUDE.md` — narrowed the "zero external libraries"
  rule to "nothing ML-related," with `regex` and `serde`/`bincode`
  named as the documented exceptions.
