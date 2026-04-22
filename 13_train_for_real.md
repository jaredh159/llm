# Stage 13: Train For Real

## What we built

The first time the model **generates recognizable English** (specifically: the
distinctive vocabulary and syntactic shape of a 19th-century Christian devotional
work). Not a new module — Stage 13 is the moment every primitive built across
Stages 1–12 gets wired into a single program (`src/bin/train.rs`) that loads a
real corpus, tokenizes it, builds and randomizes a tiny GPT, and runs a training
loop with periodic generation. The payoff is qualitative: watching the printed
samples evolve over a few thousand steps from byte-soup to plausible-looking
prose fragments.

A representative trajectory from one of the runs:

```
Step 0:    Jesus tells us beli motions ens fall timeis thisstand_ until ar hum joyve beg arise L whole
Step 1500: Jesus tells us in the conform, that in coun it for to. come is, he light, it be two
Step 2500: Jesus tells us is per, themselves of righteousness: must they be are a ild do good in; are
```

The vocabulary at step 2500 is unmistakably Christian/theological ("righteousness",
"do good", colon-then-clause structure typical of the genre). The grammar is
broken, but words are real, punctuation lands plausibly, and the *register* is
correct. This is what "the model learned" looks like at the toy scale we built.

- **`src/bin/train.rs` (new file, ~100 lines)** — the training binary. Reads
  a corpus path from `std::env::args` (defaulting to `sample.txt`), then runs
  three phases:

  1. **Load & tokenize.** Read the file, train BPE on the full text with
     `NUM_MERGES = 1024`, encode the corpus to a flat `Vec<usize>`. Print
     bytes/tokens/vocab so the compression ratio is observable.
  2. **Build & randomize.** Construct `Gpt::new` with the model
     hyperparameters, then `model.randomize_weights(&mut rng)` with a seeded
     `Rng`. Same `Rng` is reused by the training loop for offset sampling and
     by `generate` for token sampling — single deterministic stream.
  3. **Train.** `for step in 0..NUM_STEPS`: pick a random offset via
     `rng.next_range`, slice with `sample_window`, call `train_step`. Log raw
     loss every `LOG_EVERY` steps; encode `GEN_PROMPT`, call `generate`,
     decode, and print every `GENERATE_EVERY` steps.

- **All hyperparameters as `const`s at the top.** Tokenizer (`NUM_MERGES`),
  model (`CONTEXT_LEN`, `D_MODEL`, `NUM_HEADS`, `D_FF`, `NUM_LAYERS`,
  `MAX_SEQ_LEN`), training (`SEED`, `LR`, `NUM_STEPS`), observability
  (`LOG_EVERY`, `GENERATE_EVERY`, `GEN_PROMPT`, `GEN_TOKENS`). Designed so
  scaling to a larger corpus is "edit a few `const`s, swap the arg, re-run".

- **Settled hyperparameter set for the published run** (Charles Turford,
  ~107 KB):
  - Tokenizer: `NUM_MERGES = 1024` → vocab 1280, ~29.5K encoded tokens
    (3.6 bytes/token).
  - Model: `D_MODEL = 64`, `NUM_HEADS = 4`, `D_FF = 128`, `NUM_LAYERS = 4`,
    `CONTEXT_LEN = 16`, `MAX_SEQ_LEN = 64`.
  - Training: `LR = 0.01` (started at 0.05, lowered when the larger model
    bounced too aggressively), `NUM_STEPS = 5000`.

- **No new library code, no new tests.** Every primitive `train.rs` calls was
  already built and tested. The binary is the integration test — running it
  to completion, watching loss decrease, and inspecting the generations is
  the validation surface for the stage.

## Build order

1. **Scaffolded `src/bin/train.rs` with three commented phase headers and
   `todo!()` placeholders.** Hyperparameters as `const`s near the top, file
   path as a CLI arg with `sample.txt` default. Comments call out two wiring
   gotchas — the `+1` on the offset range and the `&mut FnMut() -> f32`
   borrow scoping for `generate`.

2. **Phase 1 implemented (load + tokenize), printed sanity stats.** First run
   on `sample.txt`: 134 bytes → 48 tokens with 64 merges (2.8 bytes/token).
   Bumped to a 107KB corpus: 64 merges gave only 1.7 bytes/token (vocab
   undersized for the larger text), bumped to 1024 merges → 3.6 bytes/token.

3. **Phase 2 implemented (model construction + randomize_weights).** Hit the
   first real bug: passed `token_ids.len()` (~29.5K — the corpus length) as
   `vocab_size` instead of `tokenizer.vocab_size()` (1280). Doesn't crash —
   real token ids stay in range — but inflates the model by ~23×, with the
   extra rows never receiving gradient.

4. **Discovered `MAX_SEQ_LEN = CONTEXT_LEN` is wrong for generation.** The
   scaffold suggested using `CONTEXT_LEN` for `max_seq_len`, but `pos_emb`
   has to cover the longest sequence `forward` will ever see — including
   generation, where the prompt grows by `GEN_TOKENS`. Introduced a separate
   `MAX_SEQ_LEN` const; sized so `prompt_tokens + GEN_TOKENS ≤ MAX_SEQ_LEN`.

5. **Phase 3 implemented (training loop), three more bugs surfaced in
   sequence.**

   - **Passed the entire `&token_ids` (whole corpus) as the generate prompt
     instead of the encoded `GEN_PROMPT`.** Panic on first generation
     attempt because the corpus immediately overflows `MAX_SEQ_LEN` rows
     of `pos_emb`. Fix: `tokenizer.encode(GEN_PROMPT)`.

   - **Passed `vocab_size - 1` as the upper bound for the offset
     sampler.** Result: every offset draws from `[0, 1279)`, so the model
     only ever trains on the first ~1300 tokens of the 29.5K-token corpus
     — about 4% of the data. Fix: `token_ids.len() - CONTEXT_LEN - 1`.

   - **Printed `GEN_PROMPT` *and* the decoded `ids`, but `generate`
     already returns `prompt + continuation`.** So the printout said
     "Jesus tells usJesus tells us<continuation>" — duplicated prompt.
     Fix: drop the `{GEN_PROMPT}` from the format string (or slice
     `&ids[prompt_ids.len()..]` and keep the prefix).

6. **First successful end-to-end run** on the 107KB corpus, small model
   (`D_MODEL = 32`, `NUM_LAYERS = 2`, `LR = 0.05`). Loss dropped from ~9.4
   (above the `ln(1280) ≈ 7.15` random baseline because of init bias) down
   to ~3.9 over ~2000 steps. Generations were already showing token-stream
   structure but no real words yet.

7. **Doubled the model** (`D_MODEL` 32→64, `NUM_HEADS` 2→4, `NUM_LAYERS`
   2→4, `D_FF` 64→128). Loss curve looked qualitatively slower, partly
   because each step took ~8× longer in wall time, partly because
   `LR = 0.05` over 4 layers was overstepping. Lowered to `LR = 0.01`.

8. **Hit a hard plateau around loss 5.5–6.0** (perplexity ≈ 244 vs random
   baseline of 1280) regardless of step count. The generations *kept
   improving qualitatively* — by step 2500 the model was producing real
   words from the religious-vocabulary cluster — but the loss number itself
   stopped moving. This is the SGD-without-momentum / no-LR-schedule /
   no-Adam plateau. Documented and bounced to the next stage.

## Struggles and lessons

- **Two `usize` values with very different meanings.** Three of the wiring
  bugs (`token_ids.len()` vs `tokenizer.vocab_size()`; `vocab_size` vs
  `token_ids.len() - CONTEXT_LEN - 1`; `token_ids` vs `tokenizer.encode(...)`)
  shared the same failure mode: the wrong value happened to be the same
  *type* as the right value, so the compiler couldn't help. None of the bugs
  produced a crash on the bug line — all of them either silently distorted
  training (offset bug) or panicked downstream (prompt bug). **Lesson:** in
  Rust, `usize` is the most common typewashed-meaning hazard. When two
  semantically distinct quantities both compile to `usize`, the only defenses
  are (a) sanity-checking the *magnitude* (a "vocab size" of 29,475 should
  raise an eyebrow) and (b) reading the receiving function's signature for
  what the parameter actually means. Neither defense is automatic, but both
  are cheap.

- **The off-by-96% bug was the most consequential.** The `vocab_size - 1`
  offset bound trained on 4% of the corpus. The model still showed loss
  going down, the generations still slowly improved — it just looked
  "slower than expected" relative to a model with 8× more parameters. The
  lesson: when a model with more capacity learns *less well*, the most
  likely explanation is not "model is too big" but "you're not actually
  showing it the data you think you are." Verify the data path before
  blaming the architecture.

- **Generations are a more honest signal than loss.** The loss number
  flatlined at ~5.5 around step 1000 and stayed there. The generations
  kept getting noticeably better between steps 1500 and 2500 — vocabulary
  sharpened, structure tightened, theological register became
  unmistakable. This isn't a contradiction: per-token average cross-entropy
  is dominated by the *easy* tokens (whitespace, common bigrams), and the
  remaining hard tokens are roughly equally hard before and after the
  plateau. But the *qualitative* improvements — coherent vocabulary,
  better punctuation placement — are exactly what humans notice and what
  loss can't isolate. **Lesson:** when training a generative model, log
  generations alongside loss from day one. Loss tells you when something is
  catastrophically broken; generations tell you what's actually being
  learned.

- **My scaffold conflated `CONTEXT_LEN` and `max_seq_len`.** Original
  comment claimed "we'll never feed the model a longer sequence" — false,
  because `generate` grows the sequence one token at a time and easily
  exceeds `CONTEXT_LEN` long before `GEN_TOKENS` is exhausted. Fixed by
  introducing a separate `MAX_SEQ_LEN` const. The deeper issue is that
  positional embeddings beyond `CONTEXT_LEN` never see a gradient during
  training, so generation past position `CONTEXT_LEN - 1` uses *untrained
  random* position embeddings. Works empirically (the generations look
  fine past position 16) but is on shaky theoretical ground. The
  grown-up fix is windowed generation — only ever pass the last
  `CONTEXT_LEN` tokens to `forward`. Stage 14+ territory.

- **The plateau is the lesson.** No matter what we did with LR (0.05,
  0.01, 0.005), the loss bottomed out around 5.5–6.0. This is the
  expected behavior of vanilla SGD on a small transformer with no
  momentum, no per-parameter adaptive learning rates, and no schedule.
  Real LLM training uses Adam (or AdamW) precisely because vanilla SGD
  *cannot* squeeze the last few units of loss out of a transformer
  reliably. We've now felt this in the bones, which is the right setup
  for Stage 14.

## Discussions

- **What "loss bouncing" really means.** Each `train_step` measures
  cross-entropy on a *different random window*. Window-A might be common
  text the model can predict well (low loss); window-B might be a rare
  proper noun the model has barely seen (high loss). Loss bouncing
  between e.g. 4.2 and 6.6 across consecutive steps doesn't mean the
  optimizer is unstable — it means you're sampling the data
  distribution and the data distribution has variance. Two ways to see
  through it: (a) moving average of the last N losses, (b) a fixed
  probe window measured at the same cadence — same data each time, so
  the only thing varying is the model. Both were discussed but neither
  shipped this stage; left as observability cleanup.

- **Bytes-per-token as a tokenizer health metric.** Compression ratio
  `bytes / tokens` is the cheapest proxy for "is BPE working." On the
  small `sample.txt`, 64 merges gave 2.8 bytes/token (decent for the
  size). On the 107KB corpus with the same 64 merges, ratio dropped to
  1.7 — vocab too small for the data, common subwords spilling across
  multiple tokens. Bumping to 1024 merges took ratio to 3.6 — common
  words like " the", "ing", "tion" now landing in single tokens. Rule
  of thumb: target `bytes / tokens` in the **3.0–4.5 range** for
  English; if it's below 2, your vocab is undersized for your corpus.

- **Why initial loss was *above* `ln(vocab_size)`.** The random
  baseline is `ln(1280) ≈ 7.15`, but the first logged loss was 9.36 —
  worse than uniform. This is the model being *systematically wrong*:
  randomized weights produce logits that, by accident of the
  initialization, happen to point *away* from the correct targets in
  the first window. Within ~50 steps it drops below the baseline and
  then continues falling. The "uniform" baseline assumes a model that
  guesses randomly with no opinion; a randomly-initialized model has
  strong opinions, which can be either better *or worse* than uniform
  depending on luck. By step 250–500 the gradient signal has dragged
  the logits into a regime where they're at least correlated with
  targets.

- **The dead-rows problem when vocab >> used vocab.** When we
  accidentally created the model with 29,475 "vocab" entries (instead
  of 1,280), the embedding table and output projection grew by ~23×.
  The model wasn't broken — it ran fine — but ~96% of those embedding
  rows received zero gradient (no token id in the corpus mapped to
  them) and ~96% of output projection columns produced logits that
  were always discarded (no target id ever pointed there). This is a
  generic warning: any time a parameter is conditionally used (sparse
  embeddings, mixture-of-experts, attention with masked-out heads),
  unused parameters consume memory and compute without contributing.
  Useful intuition for later when we look at MoE or sparse models.

- **CONTEXT_LEN = 16 is a hard ceiling on what loss can become.**
  Some predictions in natural text genuinely depend on context further
  back than 16 tokens — coreference resolution, long-distance
  agreement, paragraph-level topic continuation. The model has *no
  way* to use that information; it's literally not in the input. The
  irreducible loss for a 16-token context is bounded below by the
  entropy of the conditional distribution `p(next | last_16)`, which
  is strictly larger than `p(next | full_history)`. Some of the
  ~5.5 plateau is this floor, not optimizer limitation. The two
  forces (optimizer plateau + context floor) are not independently
  diagnosable from the loss number alone. Stage 14's Adam will tell us
  how much was each: if Adam pushes loss to ~3 we know the SGD
  plateau was the dominant contributor; if it sticks around 4.5–5 we
  know context length is also binding.

- **Why the scaffolded binary stays small.** Stage 13's binary is ~100
  lines — half of which are comments and `const` declarations. There's
  a temptation when "wiring up the real thing" to add CLI parsing,
  config files, tensorboard-style logging, checkpointing, eval loops,
  etc. None of that exists yet. The code is "the simplest program that
  trains and generates," and that's the right scope for the stage
  whose entire purpose is "see the wiring work end-to-end." All those
  features are valuable; none of them is the lesson of this stage.

## File structure

- **New:** `src/bin/train.rs` — the training binary. ~100 lines, no
  associated module.
- **No library changes.** Every function called from `train.rs` was
  already implemented and tested in earlier stages.
- **No new tests.** The binary is the test — running it to completion
  on a real corpus and inspecting both loss curves and generations is
  the validation.
