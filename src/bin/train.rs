// Stage 13: Train For Real.
//
// Wires every piece built so far into a single program:
//
//   1. Load a text corpus from disk.
//   2. Train a BPE tokenizer on it and encode the whole corpus
//      into a flat `Vec<usize>` of token ids.
//   3. Build a tiny GPT and randomize its weights.
//   4. Run a training loop: random offset -> sample_window ->
//      train_step. Log loss periodically; generate a sample
//      periodically so we can watch the model learn.
//
// Hyperparameters are `const`s near the top so they're easy to
// bump up as we graduate from `sample.txt` (~130 bytes) to
// larger corpora.
//
// Usage:
//     cargo run --release --bin train -- [path-to-corpus]
//
// Defaults to `sample.txt` if no path is provided.

#![allow(dead_code, unused_imports, unused_variables)]

use std::time::Instant;

use llm::generate::generate;
use llm::gpt::Gpt;
use llm::loss::cross_entropy;
use llm::rng::Rng;
use llm::tokenizer::Tokenizer;
use llm::training::{self, sample_window, train_step};

// ---------- Tokenizer ----------
// vocab_size will be 256 + NUM_MERGES. Scale this up (500-2000+)
// for larger corpora so common words/subwords fit in one token.
const NUM_MERGES: usize = 8192;

// ---------- Model ----------
const CONTEXT_LEN: usize = 128;
const D_MODEL: usize = 96;
const NUM_HEADS: usize = 4;
const D_FF: usize = 256;
const NUM_LAYERS: usize = 4;
// NB: generation past CONTEXT_LEN is on wobbly ground
const MAX_SEQ_LEN: usize = 128; // must cover both CONTEXT_LEN and (prompt + GEN_TOKENS)

// ---------- Training ----------
const SEED: u64 = 42;
const PEAK_LR: f32 = 5.0e-3;
const NUM_STEPS: usize = 250_000; // ~9.6h on calibrated 137.6ms/step
const WARMUP_STEPS: usize = 2500; // 1% absolute, fixed (not ratio of NUM_STEPS)

// ---------- Observability ----------
const LOG_EVERY: usize = 200; // print loss every N steps
const GENERATE_EVERY: usize = 5000; // print a generated sample every N steps
const GEN_PROMPT: &str = "When the light of Christ first appeared";
const GEN_TOKENS: usize = 40;
// Fixed eval set: N windows sampled once at startup, reused every log step
// to produce a lower-noise loss signal than the single-window training loss.
const NUM_EVAL_WINDOWS: usize = 32;
const EVAL_SEED: u64 = 123;

fn main() {
  let path = std::env::args()
    .nth(1)
    .unwrap_or_else(|| "fox.txt".to_string());

  // ---------- Phase 1: Load & tokenize ----------
  // Read the file, train the tokenizer on the full text, then
  // encode the whole corpus to a flat `Vec<usize>` of token ids.
  // Print the corpus byte count and final token count so we can
  // sanity-check compression (tokens < bytes means BPE is doing
  // something).
  let text = std::fs::read_to_string(path).expect("could not read train file");
  println!("\n=== Tokenization ===");
  println!(
    "Training on {} bytes with {} merges...",
    text.len(),
    NUM_MERGES
  );
  let mut tokenizer = Tokenizer::new();

  let start = Instant::now();
  tokenizer.train(&text, NUM_MERGES);

  println!("Tokenizer training took: {:?}", start.elapsed());
  println!(
    "Vocab size: {} (256 base + {} merges)",
    tokenizer.vocab_size(),
    NUM_MERGES
  );
  let token_ids = tokenizer.encode(&text);
  let vocab_size = tokenizer.vocab_size();
  println!("Num tokens: {}\n", token_ids.len());

  // ---------- Phase 2: Build & randomize model ----------
  // `vocab_size` comes from the tokenizer. `max_seq_len` is
  // `CONTEXT_LEN` — we'll never feed the model a longer sequence
  // (generate is capped by GEN_TOKENS + prompt, and we can keep
  // that under CONTEXT_LEN for now). Randomize with a seeded Rng
  // so runs are reproducible.
  let mut model = Gpt::new(
    vocab_size,
    MAX_SEQ_LEN,
    D_MODEL,
    NUM_HEADS,
    D_FF,
    NUM_LAYERS,
  );
  let mut rng = Rng::new(SEED);
  model.randomize_weights(&mut rng);
  let mut adam = llm::optimizer::Adam::new(&model, 0.0);

  // Fixed eval windows: sampled once with a separate RNG so the training
  // RNG stream is identical whether or not eval is enabled.
  let mut eval_rng = Rng::new(EVAL_SEED);
  let eval_windows: Vec<(Vec<usize>, Vec<usize>)> = (0..NUM_EVAL_WINDOWS)
    .map(|_| {
      let offset = eval_rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
      sample_window(&token_ids, offset, CONTEXT_LEN)
    })
    .collect();

  // ---------- Phase 3: Training loop ----------

  // ---------- Observability ----------

  let train_start = Instant::now();
  for step in 0..NUM_STEPS {
    let offset = rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
    let (inputs, targets) = training::sample_window(&token_ids, offset, CONTEXT_LEN);
    adam.lr = llm::optimizer::lr_schedule(step, WARMUP_STEPS, NUM_STEPS, PEAK_LR);
    let loss = training::train_step_adam(&mut model, &inputs, &targets, &mut adam);

    if step % LOG_EVERY == 0 {
      let eval_loss: f32 = eval_windows
        .iter()
        .map(|(i, t)| cross_entropy(&model.forward(i).0, t))
        .sum::<f32>()
        / eval_windows.len() as f32;
      eprintln!(
        "step={step:>5}  loss={loss:>8.4}  eval={eval_loss:>8.4}  lr={lr:>8.6}",
        lr = adam.lr,
      );
    }

    if step % GENERATE_EVERY == 0 {
      let ids = generate(
        &model,
        &tokenizer.encode(GEN_PROMPT),
        GEN_TOKENS,
        &mut || rng.next_f32(),
      );
      let decoded = tokenizer.decode(&ids);
      println!(
        "\n{}\n",
        //lossy str
        String::from_utf8_lossy(&decoded)
      );
    }
    //   - at GENERATE_EVERY cadence: encode GEN_PROMPT, call
    //     `generate`, decode, print. This is the fun part — you'll
    //     watch it evolve from gibberish to token salad to
    //     fragments of the source.
  }

  // ---------- Calibration summary ----------
  let elapsed = train_start.elapsed();
  let secs = elapsed.as_secs_f32();
  let per_step_ms = (secs * 1000.0) / NUM_STEPS as f32;
  println!("\n=== timing ===");
  println!(
    "trained {NUM_STEPS} steps in {:.1}s  ({:.1} ms/step)",
    secs, per_step_ms
  );
  for hours in [4.0f32, 8.0, 10.0, 12.0] {
    let projected_steps = (hours * 3600.0 * 1000.0 / per_step_ms) as usize;
    println!("  -> {hours:>4.1}h projected: {projected_steps:>9} steps");
  }
  //
  // Two wiring gotchas worth naming out loud:
  //
  //   (a) `sample_window` needs CONTEXT_LEN + 1 tokens in its
  //       window (the "+1" is the final target). So the highest
  //       legal offset is `tokens.len() - CONTEXT_LEN - 1`, and
  //       that's what to pass as `high` to `rng.next_range`.
  //
  //   (b) `generate` takes `&mut dyn FnMut() -> f32`. The natural
  //       closure is `|| rng.next_f32()`, but that borrows `rng`
  //       mutably — and the outer loop also borrows `rng` for
  //       `next_range`. Scope the closure in a `{ ... }` block so
  //       the borrow ends before the next iteration.
}
