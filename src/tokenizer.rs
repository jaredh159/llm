use regex::Regex;
use std::collections::HashMap;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Tokenizer {
  pub vocab: Vec<Vec<u8>>,
  special_tokens: HashMap<String, usize>,
  index: HashMap<Vec<u8>, usize>,
  merges: Vec<(usize, usize)>,
}

impl Tokenizer {
  pub fn new() -> Self {
    let mut t = Tokenizer {
      vocab: Vec::with_capacity(u8::MAX as usize),
      special_tokens: HashMap::with_capacity(8),
      index: HashMap::with_capacity(u8::MAX as usize),
      merges: vec![],
    };

    for byte in u8::MIN..=u8::MAX {
      t.vocab.push(vec![byte]);
      t.index.insert(vec![byte], byte as usize);
    }
    t
  }

  fn most_frequent_pair(id_chunks: &[Vec<usize>]) -> Option<(usize, usize)> {
    let mut pairs = HashMap::new();
    for id_chunk in id_chunks {
      for pair in id_chunk.windows(2) {
        if let [a, b] = pair {
          *pairs.entry((a, b)).or_insert(0) += 1;
        }
      }
    }
    pairs
      .into_iter()
      .max_by_key(|&(_, count)| count)
      .map(|(pair, _)| (*pair.0, *pair.1))
  }

  /// Build the `(pair → rank)` lookup used by `encode_chunk`. Rank is
  /// the position of the merge in `self.merges`, so lower rank = the
  /// merge was learned earlier and should fire first.
  ///
  /// Built once per `encode` call and reused across every pretokenized
  /// chunk in that call — the construction cost (one pass over
  /// `self.merges`) amortizes across thousands of chunks.
  fn build_pair_to_rank(&self) -> HashMap<(usize, usize), usize> {
    self
      .merges
      .iter()
      .enumerate()
      .map(|(i, &pair)| (pair, i))
      .collect()
  }

  /// Apply the learned merges to one pretokenized chunk.
  ///
  /// Old algorithm walked the full `self.merges` list (8k+ items) and
  /// did one O(chunk_len) pass per merge, even though the typical chunk
  /// has ~5 bytes and only a handful of merges ever fire on it.
  ///
  /// The fast algorithm (the standard BPE encoder): repeatedly find the
  /// lowest-rank pair currently in the sequence and apply that single
  /// merge, until no pair in the sequence is in the merge table. Same
  /// final output as the rank-ordered global passes — for any pair, the
  /// merge that "wins" is the one with the lowest rank, which is what
  /// the global-pass algorithm would have applied first too.
  ///
  /// For a chunk of length n, this runs ~n iterations (each merge drops
  /// length by 1), each scanning ~n pairs — O(n²) per chunk. With n≈5
  /// after pretokenization, that's 25 ops vs the old 8k. Cumulative
  /// speedup at scale is dramatic.
  fn encode_chunk(
    &self,
    bytes: &[u8],
    pair_to_rank: &HashMap<(usize, usize), usize>,
  ) -> Vec<usize> {
    let mut encoded: Vec<usize> = bytes.iter().map(|&b| b as usize).collect();
    while encoded.len() >= 2 {
      // Find the lowest-rank pair currently present.
      let mut best_rank = usize::MAX;
      let mut best_pos = None;
      for i in 0..encoded.len() - 1 {
        if let Some(&rank) = pair_to_rank.get(&(encoded[i], encoded[i + 1])) {
          if rank < best_rank {
            best_rank = rank;
            best_pos = Some(i);
          }
        }
      }
      let Some(pos) = best_pos else { break };
      let new_id = u8::MAX as usize + 1 + best_rank;
      encoded[pos] = new_id;
      encoded.remove(pos + 1);
    }
    encoded
  }

  pub fn add_special_token(&mut self, token: &str) -> usize {
    if let Some(id) = self.special_token_id(token) {
      return id;
    }
    let next_id = self.vocab_size();
    self.special_tokens.insert(token.into(), next_id);
    next_id
  }

  pub fn special_token_id(&self, token: &str) -> Option<usize> {
    self.special_tokens.get(token).copied()
  }

  pub fn train(&mut self, text: &str, num_merges: usize) {
    if self.special_tokens.len() > 0 {
      panic!("Must train without special tokens");
    }
    // The original starting tokens are the input bytes themselves —
    // encode_chunk's first pass before any merges fire is just byte
    // conversion, so do that directly here and skip the merge loop.
    let mut encoded: Vec<Vec<usize>> = Tokenizer::pretokenize(text)
      .iter()
      .map(|chunk| chunk.as_bytes().iter().map(|&b| b as usize).collect())
      .collect();

    // Initial pair counts across all chunks. From here on out, we
    // maintain `pair_counts` incrementally instead of rescanning every
    // chunk on every iteration — the standard fast-BPE training trick.
    // After each merge we only adjust pairs adjacent to the merge sites.
    let mut pair_counts: HashMap<(usize, usize), usize> = HashMap::new();
    for chunk in &encoded {
      for w in chunk.windows(2) {
        *pair_counts.entry((w[0], w[1])).or_insert(0) += 1;
      }
    }

    for _ in 0..num_merges {
      // Linear scan over the live pair table — cheaper than a heap at
      // these sizes, since the table stays much smaller than the corpus.
      let max = pair_counts
        .iter()
        .max_by_key(|&(_, &c)| c)
        .map(|(&p, _)| p);
      let Some(pair) = max else { break };

      self.merges.push(pair);
      let a = &self.vocab[pair.0];
      let b = &self.vocab[pair.1];
      let mut merged = Vec::with_capacity(a.len() + b.len());
      merged.extend_from_slice(a);
      merged.extend_from_slice(b);
      let new_id = self.vocab.len();
      self.vocab.push(merged.clone());
      self.index.insert(merged, new_id);

      for chunk in encoded.iter_mut() {
        apply_merge_in_place(chunk, pair, new_id, &mut pair_counts);
      }
    }
  }

  pub fn encode(&self, text: &str) -> Vec<usize> {
    let pair_to_rank = self.build_pair_to_rank();
    let mut encoded = vec![];
    for chunk in Tokenizer::pretokenize(text) {
      let mut chunk_encoded = self.encode_chunk(chunk.as_bytes(), &pair_to_rank);
      encoded.append(&mut chunk_encoded);
    }
    encoded
  }

  fn merge(ids: &[usize], pair: (usize, usize), new_id: usize) -> Vec<usize> {
    let mut merged = vec![];
    let len = ids.len();
    let mut idx = 0;
    loop {
      if idx >= len {
        break;
      }
      if ids[idx] != pair.0 || idx == len - 1 || ids[idx + 1] != pair.1 {
        merged.push(ids[idx]);
        idx += 1;
      } else {
        merged.push(new_id);
        idx += 2;
      }
    }

    merged
  }

  fn pretokenize<'a>(text: &'a str) -> Vec<&'a str> {
    let re = Regex::new(r#"'s|'t|'re|'ve|'m|'ll|'d| ?\w+| ?\d+| ?[^\s\w\d]+|\s+"#).unwrap();
    re.find_iter(text).map(|m| m.as_str()).collect()
  }

  pub fn vocab_size(&self) -> usize {
    self.vocab.len() + self.special_tokens.len()
  }

  pub fn decode(&self, token_ids: &[usize]) -> Vec<u8> {
    let mut decoded = vec![];
    for id in token_ids {
      if *id < self.vocab.len() {
        decoded.extend_from_slice(&self.vocab[*id]);
      } else if !self.special_tokens.values().any(|&sid| sid == *id) {
        panic!("Unknown token ID: {}", id);
      }
    }
    decoded
  }

  pub fn decode_debug(&self, token_ids: &[usize]) -> String {
    let mut decoded = vec![];
    for id in token_ids {
      if *id < self.vocab.len() {
        decoded.extend_from_slice(&self.vocab[*id]);
      } else if let Some(special) = self
        .special_tokens
        .iter()
        .find_map(|(s, sid)| if sid == id { Some(s) } else { None })
      {
        decoded.extend_from_slice(special.as_bytes());
      } else {
        panic!("Unknown token ID: {}", id);
      }
    }
    String::from_utf8_lossy(&decoded).to_string()
  }
}

/// Apply one BPE merge to a chunk in place (no Vec reallocation per
/// merge — the previous algorithm rebuilt the chunk on every merge,
/// per chunk, per iteration). At the same time, keep `counts`
/// consistent: every merge site changes *up to* four pair frequencies
/// (the merged pair itself, plus the pairs to its immediate left and
/// right), and tracking those incrementally is what makes the trainer
/// avoid the full-corpus rescan on every iteration.
///
/// The bookkeeping uses two-pointer compaction: `read` walks the
/// original sequence; `write` is where we're putting kept tokens.
/// "Left neighbor" of a merge site is `chunk[write - 1]` (the value
/// already written, which may itself be a `new_id` from earlier in
/// this same call). "Right neighbor" is `chunk[read + 2]` (the
/// untouched original value two ahead — the algorithm reads forward
/// only, so it's still valid).
fn apply_merge_in_place(
  chunk: &mut Vec<usize>,
  pair: (usize, usize),
  new_id: usize,
  counts: &mut HashMap<(usize, usize), usize>,
) {
  if chunk.len() < 2 {
    return;
  }
  let mut write = 0usize;
  let mut read = 0usize;
  while read < chunk.len() {
    if read + 1 < chunk.len() && chunk[read] == pair.0 && chunk[read + 1] == pair.1 {
      decrement_or_remove(counts, pair);
      if write > 0 {
        let prev = chunk[write - 1];
        decrement_or_remove(counts, (prev, pair.0));
        *counts.entry((prev, new_id)).or_insert(0) += 1;
      }
      if read + 2 < chunk.len() {
        let next = chunk[read + 2];
        decrement_or_remove(counts, (pair.1, next));
        *counts.entry((new_id, next)).or_insert(0) += 1;
      }
      chunk[write] = new_id;
      write += 1;
      read += 2;
    } else {
      chunk[write] = chunk[read];
      write += 1;
      read += 1;
    }
  }
  chunk.truncate(write);
}

fn decrement_or_remove(counts: &mut HashMap<(usize, usize), usize>, pair: (usize, usize)) {
  if let Some(c) = counts.get_mut(&pair) {
    *c -= 1;
    if *c == 0 {
      counts.remove(&pair);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn s(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
  }

  #[test]
  fn pretokenizes_text_into_chunks() {
    let chunks = Tokenizer::pretokenize("hello world, it's great");
    assert_eq!(chunks, vec!["hello", " world", ",", " it", "'s", " great"]);
  }

  #[test]
  fn no_duplicate_merges() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("ab cd. ab cd. ab cd.", 10);
    // every merged token should be unique
    let merged: Vec<_> = tokenizer.vocab.iter().skip(256).collect();
    for (i, a) in merged.iter().enumerate() {
      for (j, b) in merged.iter().enumerate() {
        if i != j {
          assert_ne!(s(a), s(b), "duplicate token at {} and {}: {:?}", i, j, s(a));
        }
      }
    }
  }

  #[test]
  fn train_merges_are_global_not_per_chunk() {
    let mut tokenizer = Tokenizer::new();
    // 2 chunks: "ab" and " ab", ask for 1 merge
    tokenizer.train("ab ab", 1);
    // should add exactly 1 merged token, not 1 per chunk
    assert_eq!(tokenizer.vocab_size(), 257); // 256 + 1
  }

  #[test]
  fn multi_merge_builds_on_previous_within_single_train() {
    let mut tokenizer = Tokenizer::new();
    // "ab" repeated many times across chunks — ask for 2 merges
    tokenizer.train("abc abc abc abc abc abc", 2);
    // merge 1: "ab" (most frequent pair)
    // merge 2: should build on that — e.g. "abc" (now "ab"+"c")
    assert_eq!(tokenizer.vocab_size(), 258); // 256 + "ab" + "abc"
    // verify the second merge actually built on the first
    assert_eq!(s(&tokenizer.vocab[257]), "abc");
  }

  #[test]
  fn train_and_encode_roundtrip() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("hello hello hello", 3);
    let ids = tokenizer.encode("hello");
    let decoded = tokenizer.decode(&ids);
    assert_eq!(s(&decoded), "hello");
    // should have merged — fewer tokens than raw bytes
    assert!(ids.len() < 5);
  }

  #[test]
  fn merges_dont_cross_word_boundaries() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("ab cd ab cd ab cd ab cd", 3);
    let ids = tokenizer.encode("ab cd");
    let decoded = tokenizer.decode(&ids);
    assert_eq!(s(&decoded), "ab cd");
    // no token should contain bytes from both "ab" and " cd"
    for id in &ids {
      let token = &tokenizer.vocab[*id];
      // a token spanning the boundary would contain both b'b' and b' '
      let has_b = token.contains(&b'b');
      let has_space = token.contains(&b' ');
      assert!(
        !(has_b && has_space),
        "token spans word boundary: {:?}",
        s(token)
      );
    }
  }

  #[test]
  fn tokenizer_starts_with_byte_vocab() {
    let tokenizer = Tokenizer::new();
    assert_eq!(tokenizer.vocab_size(), 256); // all possible bytes
  }

  #[test]
  fn special_tokens_are_assigned_after_learned_vocab() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("ab ab", 1);

    let eos_id = tokenizer.add_special_token("<|eos|>");

    assert_eq!(eos_id, 257); // 256 base bytes + 1 learned merge
    assert_eq!(tokenizer.special_token_id("<|eos|>"), Some(eos_id));
    assert_eq!(tokenizer.vocab_size(), 258); // learned vocab + EOS
  }

  #[test]
  fn multiple_special_tokens_get_distinct_consecutive_ids() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("ab ab", 1);

    let eos_id = tokenizer.add_special_token("<|eos|>");
    let user_id = tokenizer.add_special_token("<|user|>");
    let assistant_id = tokenizer.add_special_token("<|assistant|>");

    assert_eq!(eos_id, 257);
    assert_eq!(user_id, 258);
    assert_eq!(assistant_id, 259);
    assert_eq!(tokenizer.vocab_size(), 260);
  }

  #[test]
  fn decode_skips_special_tokens() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("hi hi", 1);
    let eos_id = tokenizer.add_special_token("<|eos|>");

    let mut ids = tokenizer.encode("hi");
    ids.push(eos_id);
    ids.extend(tokenizer.encode(" hi"));

    assert_eq!(s(&tokenizer.decode(&ids)), "hi hi");
  }

  #[test]
  fn decode_debug_renders_special_token_markers() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("hi hi", 1);
    let eos_id = tokenizer.add_special_token("<|eos|>");
    let user_id = tokenizer.add_special_token("<|user|>");

    let mut ids = tokenizer.encode("hi");
    ids.push(eos_id);
    ids.push(user_id);
    ids.extend(tokenizer.encode(" hi"));

    assert_eq!(tokenizer.decode_debug(&ids), "hi<|eos|><|user|> hi");
  }

  #[test]
  fn decode_debug_handles_non_utf8_byte_tokens_lossily() {
    let tokenizer = Tokenizer::new();
    let expected = String::from_utf8_lossy(&[b'a', 255]).into_owned();

    assert_eq!(tokenizer.decode_debug(&[b'a' as usize, 255]), expected);
  }

  #[test]
  #[should_panic]
  fn decode_panics_on_unknown_token_ids() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.add_special_token("<|eos|>");

    tokenizer.decode(&[tokenizer.vocab_size()]);
  }

  #[test]
  fn adding_same_special_token_twice_is_idempotent() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("ab ab", 1);

    let first_eos_id = tokenizer.add_special_token("<|eos|>");
    let second_eos_id = tokenizer.add_special_token("<|eos|>");

    assert_eq!(second_eos_id, first_eos_id);
    assert_eq!(tokenizer.special_token_id("<|eos|>"), Some(first_eos_id));
    assert_eq!(tokenizer.vocab_size(), 258); // 256 base bytes + 1 merge + 1 EOS
  }

  #[test]
  #[should_panic]
  fn train_panics_after_special_tokens_are_registered() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.add_special_token("<|eos|>");

    tokenizer.train("ab ab", 1);
  }

  #[test]
  fn encode_uses_learned_merges() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("aaabbc", 1); // learns to merge [a,a]
    let ids = tokenizer.encode("aab");
    // [a,a] should be a single token, b another — 2 tokens not 3
    assert_eq!(ids.len(), 2);
  }

  #[test]
  fn train_merges_build_on_each_other() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("aaaa", 2);
    // step 1: [a,a] appears 3 times → merges to new token
    // step 2: [aa,aa] appears → merges to "aaaa"
    assert_eq!(tokenizer.vocab_size(), 258); // 256 base bytes + aa + aaaa
    assert_eq!(s(&tokenizer.decode(&tokenizer.encode("aaaa"))), "aaaa");
  }

  #[test]
  fn train_adds_merges_to_vocab() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("aaabbc", 1);
    // one merge: [a,a] is most frequent, so vocab gains it
    assert_eq!(tokenizer.vocab_size(), 257); // 256 base bytes + "aa"
    assert_eq!(s(&tokenizer.decode(&tokenizer.encode("aa"))), "aa");
  }

  #[test]
  fn decode_inverts_encode() {
    let tokenizer = Tokenizer::new();
    assert_eq!(s(&tokenizer.decode(&tokenizer.encode("abcba"))), "abcba");
  }

  #[test]
  fn merges_pair_into_new_id() {
    // [a,a,b,a,a] merging (a,a) → new_id=3 gives [3,b,3]
    let ids = vec![0, 0, 1, 0, 0];
    let merged = Tokenizer::merge(&ids, (0, 0), 3);
    assert_eq!(merged, vec![3, 1, 3]);
  }

  #[test]
  fn finds_most_frequent_pair() {
    let ids = vec![vec![0, 0, 0, 0, 1, 1]];
    let pair = Tokenizer::most_frequent_pair(&ids);
    assert_eq!(pair, Some((0, 0))); // (0,0) appears 3 times, (0,1) and (1,1) once each
  }

  #[test]
  fn encodes_text_as_token_ids() {
    let tokenizer = Tokenizer::new();
    let pair_to_rank = tokenizer.build_pair_to_rank();
    let ids = tokenizer.encode_chunk(b"abba", &pair_to_rank);
    assert_eq!(ids[0], ids[3]); // both b'a'
    assert_eq!(ids[1], ids[2]); // both b'b'
    assert_ne!(ids[0], ids[1]); // b'a' != b'b'
    assert_eq!(ids.len(), 4);
  }
}
