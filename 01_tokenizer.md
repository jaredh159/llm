# Stage 1: BPE Tokenizer

## What we built

A byte-level BPE (Byte Pair Encoding) tokenizer from scratch in Rust, with no
dependencies except `regex` for pre-tokenization. The tokenizer lives in
`src/tokenizer.rs` and consists of:

- **Tokenizer struct** — holds a vocabulary (`Vec<Vec<u8>>`), a reverse index
  (`HashMap<Vec<u8>, usize>`) for fast encoding, and a list of learned merge
  pairs (`Vec<(usize, usize)>`)
- **train()** — takes a `&str` and a number of merges, pre-tokenizes into
  chunks, then iteratively finds the most frequent adjacent pair across all
  chunks, merges it into a new token, and updates the working sequences
- **encode()** — pre-tokenizes text, then for each chunk maps bytes to IDs and
  replays the learned merges in order
- **decode()** — maps token IDs back to byte sequences and concatenates
- **pretokenize()** — regex split using the GPT-2 pattern to isolate words,
  contractions, punctuation, and whitespace before BPE operates

## Build order

We built it incrementally, test-first:

1. **Char vocab** — `from_text()` to extract unique characters and assign IDs.
   Started with `HashSet<char>` for deduplication, `Vec<String>` for the vocab.

2. **Encode** — map text to a sequence of token IDs. Initially a linear scan
   through the vocab vec, later optimized with a `HashMap<String, usize>` for
   O(1) lookup. Learned that you need two data structures (vec for decode,
   hashmap for encode) because the lookups go in opposite directions.

3. **Decode** — map token IDs back to text. Simple index into the vocab vec.

4. **Most frequent pair** — find the most common adjacent pair in a sequence of
   IDs. Uses `windows(2)` to slide over pairs, counts with a HashMap. Had a
   flaky test because the original input had tied pair frequencies, which meant
   HashMap iteration order determined the winner nondeterministically.

5. **Merge** — given a sequence of IDs and a pair, replace every occurrence of
   that pair with a new single ID. Walk with an index (not an iterator) so you
   can skip ahead by 2 when you find a match.

6. **Train** — the core BPE loop: encode text, find best pair, merge it into a
   new token, add to vocab, update the encoded sequences, repeat N times. Had to
   store the merge pairs on the struct so encode could replay them later.

7. **Byte-level refactor** — switched from `char`/`String` to `u8`/`Vec<u8>`.
   Pre-populated the vocab with all 256 possible bytes so any input is
   encodable. Constructor changed from `from_text(&str)` to `new()`.

8. **Pre-tokenization** — added regex-based splitting using the GPT-2 pattern so
   BPE merges can't cross word boundaries. Required restructuring: `train()` and
   `encode()` now accept `&str`, pre-tokenize into chunks, and operate on each
   chunk independently via internal `encode_chunk()`.

9. **Global merge counting** — discovered that counting pairs across chunks by
   flattening into a single vec was wrong (counted phantom pairs across chunk
   boundaries, causing duplicate merges). Fixed `most_frequent_pair` to accept
   `&[Vec<usize>]` and count within each chunk separately.

## Struggles and lessons

- **HashSet ordering** — caused a flaky test early on. IDs assigned to chars
  were nondeterministic across runs. Solved by using BTreeSet or by writing
  tests that only assert on relative properties (same char = same ID) rather
  than specific ID values.

- **Flaky pair frequency test** — the original test input had two pairs tied at
  the same frequency, so the "winner" depended on HashMap iteration order.
  Simplified the input so one pair was a clear winner.

- **Encode not replaying merges** — after training, `encode()` was still just
  mapping individual chars/bytes to IDs. Needed to replay the learned merges in
  order after the initial byte mapping. The key insight: the first merge gets ID
  `256` (right after the 256 base bytes), and each subsequent merge increments
  from there.

- **Off-by-one on merge IDs** — `u8::MAX as usize` is 255, but the first merge
  ID should be 256. Easy to get wrong.

- **Train per-chunk vs global** — initial implementation ran `num_merges` per
  chunk instead of globally. Fixed by having the merge loop in `train()` count
  pairs across all chunks, pick the global winner, then apply the merge to each
  chunk's ID sequence.

- **Flattening chunks for pair counting** — concatenating all chunk ID sequences
  before counting pairs created phantom pairs at chunk boundaries. These phantom
  pairs won the frequency contest and got merged repeatedly, producing dozens of
  duplicate vocab entries (visible in the playground as endless `". "` tokens).
  Fixed by iterating chunks independently.

- **Merges not building on each other within a single train call** — needed to
  update the encoded chunk sequences after each merge so the next iteration sees
  the merged tokens. Used `Tokenizer::merge()` on each chunk in-place rather
  than re-encoding from scratch each step.

## Discussions

- **Why BPE over other tokenization?** — BPE was invented by Philip Gage in 1994
  as a compression algorithm, adapted for NLP by Sennrich et al. in 2016, and
  popularized by OpenAI with GPT-2. It's the dominant approach in modern LLMs.

- **Why byte-level?** — Operating on bytes (not chars) means the base vocab is
  exactly 256 entries and every possible input is encodable. No "unknown token"
  needed. This is how GPT-2 and later models work.

- **Why pre-tokenize?** — Without pre-tokenization, BPE can merge across word
  boundaries (e.g., the "e" at the end of "the" with the space before "dog"),
  producing meaningless tokens. GPT-2's regex pattern splits on word boundaries
  first, then BPE operates within each chunk. Tokens end up corresponding to
  real linguistic units like " the", " running", etc.

- **Vocab size tradeoffs** — larger vocab = fewer tokens per text (more efficient
  inference, more meaning per context window) but more parameters in the
  embedding table and rare tokens get undertrained. Current frontier models land
  around 100k-200k. GPT-2/3 used ~50k, GPT-4 uses ~100k.

- **Tokenizer training is negligible cost** — trained once, serialized to disk,
  reused forever. A few hours of CPU vs millions of GPU-hours for the actual
  model training.

- **Is tokenization a solved problem?** — mostly, but active research threads
  include byte-level models that skip tokenization entirely (Meta's MegaByte),
  better multilingual tokenization (current tokenizers are English-biased), and
  code-aware tokenization.

## Playground binary

`src/bin/bpe_playground.rs` — a CLI tool for experimenting with the tokenizer.

**Usage:**
```
cargo run --bin bpe_playground -- <num_merges> <train_file> <sample_text>
```

**Arguments:**
1. `num_merges` — number of BPE merge steps to perform
2. `train_file` — path to a text file to train on
3. `sample_text` — text string to encode and decode

**Output:**
- Training time and vocab size
- All learned tokens displayed in 8-column format
- The sample text encoded as token IDs with string representations
- Roundtrip verification (encode then decode, check for match)

**Example:**
```
cargo run --bin bpe_playground -- 50 corpus.txt "The quick brown fox"
```

## File structure

```
src/
  lib.rs          — crate root, exports tokenizer module
  main.rs         — placeholder main binary
  tokenizer.rs    — the BPE tokenizer and 14 unit tests
  bin/
    bpe_playground.rs — CLI playground for experimenting
```
