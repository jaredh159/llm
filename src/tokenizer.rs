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

  fn encode_chunk(&self, bytes: &[u8]) -> Vec<usize> {
    let mut encoded = vec![];
    for byte in bytes {
      encoded.push(*byte as usize);
    }
    for (i, pair) in self.merges.iter().enumerate() {
      // vocab consists of first all chars, then merges are
      // on top of that, so we can index into the merges after chars
      let new_id = u8::MAX as usize + i + 1;
      encoded = Tokenizer::merge(&encoded, *pair, new_id);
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
    let chunks = Tokenizer::pretokenize(text);
    let mut encoded = vec![];
    for chunk in &chunks {
      encoded.push(self.encode_chunk(chunk.as_bytes()));
    }

    for _ in 0..num_merges {
      // count pairs across all of them, pick global winner
      if let Some(pair) = Tokenizer::most_frequent_pair(&encoded) {
        self.merges.push(pair);
        let a = &self.vocab[pair.0];
        let b = &self.vocab[pair.1];
        let mut merged = Vec::with_capacity(a.len() + b.len());
        merged.extend_from_slice(&a);
        merged.extend_from_slice(&b);
        let new_id = self.vocab.len();
        self.vocab.push(merged.clone());
        self.index.insert(merged, new_id);
        // merge within all chunks
        for chunk_ids in encoded.iter_mut() {
          *chunk_ids = Tokenizer::merge(chunk_ids, pair, new_id);
        }
      }
    }
  }

  pub fn encode(&self, text: &str) -> Vec<usize> {
    let mut encoded = vec![];
    for chunk in Tokenizer::pretokenize(text) {
      let mut chunk_encoded = self.encode_chunk(chunk.as_bytes());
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
    let ids = tokenizer.encode_chunk(b"abba");
    assert_eq!(ids[0], ids[3]); // both b'a'
    assert_eq!(ids[1], ids[2]); // both b'b'
    assert_ne!(ids[0], ids[1]); // b'a' != b'b'
    assert_eq!(ids.len(), 4);
  }
}
