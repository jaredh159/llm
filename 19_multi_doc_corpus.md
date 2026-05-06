# Stage 19: Multi-Document Corpus + EOS

## What we built

The training pipeline used to treat the corpus as a single text file —
`fox.txt`, read once into a `String`, encoded once into a flat token
stream, sampled from with random windows. The model couldn't tell where
one document ended and the next began, and BPE merges could (in
principle) span document seams.

After this stage:

- **`Tokenizer` has a special-tokens registry.** `add_special_token` /
  `special_token_id` give specials stable, queryable ids assigned after
  the learned vocab. `vocab_size()` counts both learned merges and
  registered specials. `decode()` silently skips specials (so generated
  text round-trips cleanly); `decode_debug()` renders them as their
  literal name (`<|eos|>`) for diagnostic prints. `train()` panics if
  any special is already registered — see the discussion below for why
  the ordering constraint is real.
- **`corpus.rs` (new module)** with `CorpusDocument`,
  `read_corpus_documents`, and `corpus_paths_from_args`. The train
  binary's argv parser routes through here; each path gets its own
  `CorpusDocument`. `corpus_paths_from_args` panics if no paths are
  supplied — explicit-only, no `fox.txt` default fallback.
- **`training::encode_documents_with_eos`** encodes each document
  independently with the trained tokenizer, then splices the EOS token
  id between adjacent documents. No trailing EOS — the splice is
  *between*, not *after*. This is what guarantees no merge can span a
  document boundary even within the resulting joined stream.
- **`generate::generate_until_eos`** is `generate` plus an early stop
  when the sampled token id equals `eos_id`. Lets the model end
  generation at a learned document boundary instead of always running
  to `max_new_tokens`.
- **`bin/train` rewired end-to-end.** Multi-doc input, EOS registered
  after tokenizer training, per-doc encoding with EOS splices, corpus
  inventory printed at startup. Resume branch follows the same path,
  using the EOS that's already on the loaded tokenizer.
- **`bin/token_entropy` (new diagnostic).** Reports unigram entropy of
  a corpus under the trained tokenizer, plus the top-N most frequent
  tokens. Useful as a "is this corpus information-rich at this vocab
  size" gut check before committing to a training run.
- **A second corpus file** (`turford.txt`) sits alongside `fox.txt`. A
  much larger expansion is being assembled in parallel — see
  *What's next*.

The stage took place across two sessions: bulk of the data-side
implementation (special tokens registry, `encode_documents_with_eos`,
`generate_until_eos`, `corpus.rs`, `token_entropy.rs`) in the first;
the train-binary rewire, corpus inventory, and cleanup in the second.

## Build order

1. **Special-tokens registry on `Tokenizer`.** Originally the plan was
   `EOS_ID = 256 + NUM_MERGES` as a global constant. Talked it out and
   landed on a registry instead (see Discussions). 10 new tests cover
   id assignment, idempotency, multi-special distinct ids, decode
   skipping, decode_debug rendering, and the train-after-specials panic.
2. **`encode_documents_with_eos` in `training.rs`.** Three tests: basic
   splicing, custom (non-EOS) separator id, and the load-bearing
   "merges don't cross documents" test that drove the per-doc-encode
   semantics.
3. **`generate_until_eos` in `generate.rs`.** One test, with a model
   biased to deterministically sample EOS first.
4. **`corpus.rs` module.** Read documents from paths; argv parsing.
5. **Checkpoint round-trip for special tokens.** New test confirming
   `add_special_token` survives `save` → `load`. Round-trip already
   covered the rest of the tokenizer; this just exercises the new
   `HashMap` field.
6. **`bin/token_entropy`** — diagnostic bin, mirrors `bin/train`'s
   tokenizer-loading logic.
7. **`bin/train` rewire.** This was the integration step: argv →
   `corpus_paths_from_args` → `read_corpus_documents` → docs hoisted
   above the resume/fresh branching → tokenizer either loaded (with
   EOS already present) or trained-then-EOS-registered → both branches
   end calling `encode_documents_with_eos` with the same `eos_id`.
8. **Corpus inventory print** added after the if/else, so both branches
   show it. Per-doc counts come from re-encoding each doc once
   (duplicate work, trivial vs a 300k-step training loop).
9. **Cleanup pass.** Killed dead `path` / `text` scaffolding from the
   old single-file flow; lifted `eos_id` into the if/else binding tuple
   so the generate callsite doesn't re-look-it-up by string every 5000
   steps; replaced the hardcoded "+1 special" in the vocab-size
   eprintln with a computed `n_specials`.

## Discussions

### Why a special-tokens registry instead of `EOS_ID = 256 + NUM_MERGES`

The original Stage 19 plan reserved EOS as a global constant tied to
two unrelated knobs (the fixed byte vocab and the tokenizer-training
hyperparameter `NUM_MERGES`). It works, but exposes a hidden coupling:
anyone changing `NUM_MERGES` has to remember EOS_ID changes too, and
the relationship is invisible from the tokenizer's own API.

The registry version keeps the EOS id internal to the tokenizer and
queryable by name. Concrete payoffs:

- **Self-contained.** The id is whatever `vocab_size()` happened to be
  at registration time. No external dependency on `NUM_MERGES`.
- **Multi-special-token-ready.** Adding `<|user|>`, `<|assistant|>`,
  or anything else is one line. With the constant approach it would
  be a parallel set of constants all needing kept in sync.
- **Checkpoint round-trip is automatic.** The registry is just a
  `HashMap<String, usize>` field on `Tokenizer`. Bincode handles it
  like any other field; no migration code.

The cost is a tiny amount of indirection at lookup sites
(`tokenizer.special_token_id("<|eos|>").unwrap()`). We pay for it once
per train-loop entry by hoisting `eos_id` to a local — the lookup
doesn't recur in any hot path.

### Why `tokenizer.train` panics if specials are already registered

The pretokenizer regex doesn't recognize special-token strings. If
specials were registered before training, `train` would either:

- **Pretokenize them like ordinary text** — a literal `<|eos|>` would
  be split into `<`, `|`, `eos`, `|`, `>` chunks, BPE would learn
  merges for those character sequences, and the registered EOS id
  would collide with whatever id the merges happened to produce.
- Or require teaching the pretokenizer to skip special-token strings,
  which is a real complication for a learning project.

Panicking is the cheapest possible fence: assignment of special ids
*must* happen after `train`, when the learned vocab is final. The
panic message tells the caller exactly that. Three test cases drive
it: train-then-add (works), add-then-train (panics), and
add-twice-same-token (idempotent — same id back, no panic).

### Why join with `"\n"` for tokenizer training, and why that's actually safe

The fresh-init branch trains the BPE tokenizer on
`docs_texts.join("\n")` — every document concatenated into one giant
string. The natural worry: this leaks across-document signal into the
merges. A merge could conceivably learn "end-of-one-doc +
start-of-next" as a high-frequency pair.

It doesn't, for one reason: the pretokenizer regex matches whitespace
runs as their own chunks, so `\n` between documents becomes its own
chunk and no character pair spans the boundary. BPE only merges
*within* chunks, never across.

If we'd joined with `""` (empty), this would be a real bug — the last
word of one doc and the first word of the next would form a single
pretokenizer chunk, and a merge could incorporate the seam. The
`"\n"` choice is load-bearing, not aesthetic.

### Why `encode_documents_with_eos` doesn't end with EOS

The semantics are *EOS as document separator*, not *EOS as
end-of-stream marker*. Two reasons:

1. **Symmetry.** `[doc_a, EOS, doc_b]` reads as "two documents, one
   boundary." `[doc_a, EOS, doc_b, EOS]` reads as "two documents and
   then... what?" — the trailing EOS implies an empty third document.
2. **Window sampling stays clean.** Random windows over the joined
   stream sometimes straddle a boundary; that's the model's training
   signal for what an EOS event looks like *between* content. A
   trailing EOS at the very end of the stream produces windows where
   EOS is the last meaningful token, with nothing predicting anything
   after — useful only if EOS were also being used as a sequence
   terminator at training time, which it isn't.

The implementation pushes EOS after each doc and `pop()`s the trailing
one. Slightly inelegant; the alternative (interleaving with `intersperse`
or hand-managing the iteration) was uglier.

### `decode` vs `decode_debug` and why both exist

`decode` is the production path: it skips special tokens entirely so
the output is clean text suitable for the user. `decode_debug` renders
specials inline as their literal name (`hi<|eos|><|user|>` style).

Both exist because they serve different consumers. The training loop's
periodic generation samples need clean output for eyeballing model
quality. Diagnostic prints (e.g. dumping a window of training data to
verify boundaries are where they should be) need to *see* the EOS
markers — without rendering, an EOS in the stream would just be
invisibly missing from the decoded string.

### Corpus inventory and the per-doc-count tradeoff

The inventory prints num docs, per-doc token counts, and total tokens.
Per-doc counts aren't returned by `encode_documents_with_eos` — it
just hands back the joined stream. So the inventory re-encodes each
doc once on its own to get the count. That duplicates work.

Considered alternatives:

- **Modify `encode_documents_with_eos`** to return
  `(joined_ids, per_doc_lengths)`. Cleaner data flow, but pushes a
  diagnostic concern into a function whose job is encoding.
- **Skip per-doc counts**, print only total tokens. Cheapest, least
  informative. With a one-doc corpus the count is trivially recoverable;
  with many docs of varying length it's the most useful number for
  noticing one document is anomalously huge or tiny.

Picked re-encoding because the cost is tiny next to a 300k-step
training loop, and it keeps `encode_documents_with_eos` single-purpose.
A nice side benefit: `token_ids.len() - sum(per_doc_lens)` should
exactly equal the number of EOS markers (= `docs.len() - 1`), which
the inventory prints — built-in sanity check that the splicing is
correct.

### Why `bin/train`'s argv parser doesn't default to `fox.txt`

Earlier the binary defaulted to `fox.txt` if no path was supplied.
`corpus_paths_from_args` panics instead. Two reasons:

- **Multi-doc means defaults are confusing.** "Default to one
  document" was sensible when the binary was single-doc. With
  multi-doc, "default to a one-element list" is an oddly specific
  starting state that hides the real configuration knob.
- **Explicit invocation forces the question.** The training run
  composition is now genuinely a parameter — which corpus, which
  subset of corpus files. Failing fast at startup is better than
  silently training on the wrong thing.

### What about the held-out eval split?

The original Stage 19 plan included a held-out eval split as Phase 2.
Deferred to Stage 20 because the corpus expansion underway (next
section) materially changes what the right held-out approach is. It
would have been a waste to wire held-out logic for a 2-doc corpus and
then redo it for an 80-doc corpus.

## Struggles and lessons

- **The single-blob encode bug snuck through the train rewire.** Fresh
  branch ended with `let token_ids = tokenizer.encode(&text)` where
  `text` was the leftover single-file read from the old single-corpus
  flow. Tokenizer was correctly trained on all docs (via
  `docs_texts.join("\n")`), but the *training stream* was only the
  first file. The resume branch already used
  `encode_documents_with_eos` correctly, so the asymmetry was the
  giveaway. **Lesson:** when refactoring two parallel branches that
  should do the same thing, scan for asymmetry as a first-pass
  bug-spotter — if the two paths differ in any non-essential way, one
  of them is wrong.

- **The crate-level `#![allow(dead_code, unused_imports,
  unused_variables)]` on `bin/train.rs` masked the dead scaffolding.**
  After the multi-doc rewire, `path` and `text` were both unused — but
  `text.len()` was still being printed in the "training tokenizer on
  N bytes" eprintln, where N was the wrong number (just fox.txt's
  bytes, not the actual training corpus). The compiler would have
  warned about both. Allow lints turned that warning off. **Lesson:**
  crate-level allow lints make refactors look done when they aren't.
  Worth a periodic sweep to remove them and see what falls out.

- **`eos_id` was being looked up by string in two places.** Resume
  branch and the inside-the-loop generate callsite both did
  `tokenizer.special_token_id("<|eos|>").unwrap()`. Trivial
  perf-wise, but a bug-magnet — if the EOS string ever changes, two
  sites need updating. Lifted into the if/else binding tuple.
  **Lesson:** the same lookup in two places is one place too many,
  even when neither is hot.

- **Hardcoded "+1 special" in the vocab-size eprintln would lie the
  moment a second special is registered.** Changed to compute
  `n_specials = tokenizer.vocab_size() - tokenizer.vocab.len()`.
  **Lesson:** any printed breakdown that hardcodes a count is a
  future-bug; either compute the components or don't print the
  breakdown.

- **Picking the registry over the constant was the right call but
  needed talking out.** The CLAUDE.md plan said "Reserve `EOS_ID = 256 +
  NUM_MERGES`" — the constant approach. The registry was an upgrade
  surfaced during implementation. Worth flagging that planning-stage
  choices are *guesses* about the right design, not commitments;
  implementation regularly reveals a better shape, and the plan should
  bend.

## What's next

### Stage 20: Held-out eval split (carrying on the original Phase 2 work)

The goal stays the same as the deferred Phase 2: stop building eval
windows from the same token stream the model trains on. Today's
"eval loss" is contaminated by memorization, and a v1-vs-v2
comparison on it isn't unambiguous evidence of which model is better.
With a held-out split, train-eval vs held-out-eval gap *is* the
memorization signal, and held-out loss alone is a real generalization
number.

What changes from the original plan: the corpus is being expanded to
~85–90MB of Quaker writing (many books, split into per-chapter files
for natural EOS boundaries) plus the entire King James Version of the
Bible as a stylistically related but distinct source. With that scale,
the recommendation shifts:

- **Hold out ~5% of *chapters* by stable hash of filename.** Not "one
  whole document" (too coarse — one whole book is a topical-isolation
  test, not a generalization test). Not "tail-slice 5% of the joined
  stream" (cuts chapters mid-stream). Stable hash on filename means
  the held-out set is deterministic across resumes and stable as new
  chapters get added.
- **Train the BPE tokenizer on a representative subset of training
  chapters, not the full 85MB.** BPE is statistical; merges learned
  from ~5–10MB of representative text are essentially identical to
  merges from 85MB. Full-corpus tokenizer training would also be
  painfully slow at the current `most_frequent_pair` impl
  (~8192 passes over millions of chunks). The held-out chapters must
  be excluded from the tokenizer-training subset to preserve causal
  isolation — otherwise the merges are subtly tuned to held-out
  vocabulary.
- **Keep a parallel train-eval sample.** Same window-sampling logic as
  today, but pinned (so it's stable across resumes). Gap between
  train-eval loss and held-out-eval loss = memorization signal.

### Corpus expansion (parallel content work, not coding)

A much larger Quaker corpus (~85–90MB) is being assembled and split
into per-chapter files. EOS will land between every chapter, giving
the model many natural document-boundary training signals per book.
The KJV Bible is being added as a stylistically related but distinct
source — same archaic-English register but very different content
distribution.

At this scale the model-vs-data ratio shifts:

- v1 shape (~2M params) sees ~25M tokens (≈85MB at ~3.5 bytes/token).
  Roughly Chinchilla-optimal at this size.
- v2 shape (~5–7M params) becomes data-undertrained at 25M tokens —
  but undertrained is a better failure mode than memorization, and
  v2 wasn't actually beating v1 anyway.
- Memorization regime drops from v1/v2's 55–66× per-token to ~1.5×
  per-token over 300k steps × ctx-128. That alone is most of the
  methodology fix Stage 19 was reaching for.

Wall-clock cost of fresh init goes up — full-corpus encoding is
proportional to corpus size, and the current encoder isn't optimized
for big inputs. This is a one-time cost per fresh init (then cached
in the checkpoint), but worth knowing it's now a multi-minute
operation, not a few seconds.

### Stages 21+ (still as originally planned for Stage 19)

- **Diagnostic logging**: unclipped grad norm, per-layer mean attention
  entropy at eval, persist trajectory to `loss.csv`.
- **Validation training run** at v1 shape on the new pipeline to
  measure ms/step and quantify the train-eval vs held-out-eval gap.
- **Scale carefully** — one knob at a time.

## File structure

- **New:** `src/corpus.rs` — `CorpusDocument`, `read_corpus_documents`,
  `corpus_paths_from_args`. Two tests covering doc reading and explicit
  argv handling.
- **New:** `src/bin/token_entropy.rs` — diagnostic bin reporting
  unigram entropy and top-N tokens for a corpus under the trained (or
  loaded) tokenizer.
- **Modified:** `src/lib.rs` — added `pub mod corpus;`.
- **Modified:** `src/tokenizer.rs` — `special_tokens: HashMap<String,
  usize>` field on `Tokenizer`; `add_special_token`,
  `special_token_id`; `vocab_size()` updated; `decode()` now silently
  skips specials; `decode_debug()` renders them; `train()` panics if
  specials are pre-registered. ~10 new tests.
- **Modified:** `src/training.rs` — `encode_documents_with_eos(&Tokenizer,
  &[&str], usize) -> Vec<usize>`. Three tests.
- **Modified:** `src/generate.rs` — `generate_until_eos(&Gpt, &[usize],
  usize, usize, &mut dyn FnMut() -> f32) -> Vec<usize>`. One test.
- **Modified:** `src/checkpoint.rs` — new round-trip test for
  tokenizer special tokens.
- **Modified:** `src/bin/train.rs` — multi-doc argv handling, EOS
  registration, per-doc encoding with EOS splices, corpus inventory
  print, dead-code cleanup, `eos_id` lifted into the if/else binding.
- **Modified:** `src/transformer_block.rs` — minor whitespace/comment
  edits, no behavioral change.
- **Added file:** `turford.txt` — second corpus document. Larger
  Quaker corpus expansion in progress.
