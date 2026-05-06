// One-off corpus/tokenizer diagnostic.
//
// Mirrors `src/bin/train.rs` closely enough to answer:
//   "What is the unigram entropy of this corpus after training tokenization?"
//
// Usage:
//     cargo run --release --bin token_entropy -- [path-to-corpus]
//     cargo run --release --bin token_entropy -- --fresh [path-to-corpus]
//
// Defaults to `fox.txt`. By default, if `checkpoint.bin` exists, this
// uses the tokenizer inside it, matching train.rs resume behavior. Pass
// `--fresh` to ignore the checkpoint and train a new tokenizer with
// train.rs's NUM_MERGES setting.

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use llm::checkpoint::{self, Checkpoint};
use llm::tokenizer::Tokenizer;

const NUM_MERGES: usize = 8192;
const CHECKPOINT_PATH: &str = "checkpoint.bin";

fn main() {
  let mut fresh = false;
  let mut path = "fox.txt".to_string();

  for arg in std::env::args().skip(1) {
    if arg == "--fresh" {
      fresh = true;
    } else {
      path = arg;
    }
  }

  let text = std::fs::read_to_string(&path).expect("could not read corpus file");
  let ckpt_path = Path::new(CHECKPOINT_PATH);

  let tokenizer = if ckpt_path.exists() && !fresh {
    eprintln!("loading tokenizer from {}", ckpt_path.display());
    let Checkpoint { tokenizer, .. } = checkpoint::load(ckpt_path).expect("checkpoint load failed");
    tokenizer
  } else {
    eprintln!(
      "training tokenizer on {} bytes with {} merges",
      text.len(),
      NUM_MERGES,
    );
    let mut tokenizer = Tokenizer::new();
    let t0 = Instant::now();
    tokenizer.train(&text, NUM_MERGES);
    eprintln!("tokenizer training took {:?}", t0.elapsed());
    tokenizer
  };

  let token_ids = tokenizer.encode(&text);
  let counts = token_counts(&token_ids);
  let entropy_nats = unigram_entropy_nats(&counts, token_ids.len());
  let entropy_bits = entropy_nats / std::f64::consts::LN_2;

  println!("corpus: {path}");
  println!("bytes: {}", text.len());
  println!("tokens: {}", token_ids.len());
  println!("vocab_size: {}", tokenizer.vocab_size());
  println!("unique_tokens_seen: {}", counts.len());
  println!("unigram_entropy_nats: {:.6}", entropy_nats);
  println!("unigram_entropy_bits: {:.6}", entropy_bits);
  println!("effective_uniform_vocab: {:.2}", entropy_nats.exp());

  println!("\ntop tokens:");
  for (id, count) in top_counts(&counts, 20) {
    let p = count as f64 / token_ids.len() as f64;
    let percent = p * 100.0;
    let bytes = &tokenizer.vocab[id];
    println!(
      "{id:>5}  {count:>8}  {percent:>8.4}%  {:?}",
      String::from_utf8_lossy(bytes),
    );
  }
}

fn token_counts(token_ids: &[usize]) -> HashMap<usize, usize> {
  let mut counts = HashMap::new();
  for &id in token_ids {
    *counts.entry(id).or_insert(0) += 1;
  }
  counts
}

fn unigram_entropy_nats(counts: &HashMap<usize, usize>, total: usize) -> f64 {
  counts
    .values()
    .map(|&count| {
      let p = count as f64 / total as f64;
      -p * p.ln()
    })
    .sum()
}

fn top_counts(counts: &HashMap<usize, usize>, n: usize) -> Vec<(usize, usize)> {
  let mut pairs: Vec<_> = counts.iter().map(|(&id, &count)| (id, count)).collect();
  pairs.sort_by_key(|&(id, count)| (std::cmp::Reverse(count), id));
  pairs.truncate(n);
  pairs
}
