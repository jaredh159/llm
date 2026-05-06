// Stage 13: Train For Real (+ Stage 17 checkpoint resume).
//
// On startup, looks for `checkpoint.bin` in the current directory:
//   - Found: load model + Adam + tokenizer + step counter from it,
//     skip tokenizer training, and resume the loop at `adam.t`.
//   - Missing: train the tokenizer fresh, build a randomized model,
//     start at step 0.
//
// Saves a checkpoint every CHECKPOINT_EVERY steps (and once at end).
// Writes are atomic — write `checkpoint.bin.tmp`, then rename over
// `checkpoint.bin` — so a SIGINT mid-write never corrupts the live
// file. Delete `checkpoint.bin` between runs to start fresh.
//
// Usage:
//     cargo run --release --bin train -- [path-to-corpus]
//
// Defaults to `fox.txt` if no path is provided.

#![allow(dead_code, unused_imports, unused_variables)]

use std::path::Path;
use std::time::Instant;

use llm::checkpoint::{self, Checkpoint};
use llm::generate::generate;
use llm::gpt::Gpt;
use llm::loss::cross_entropy;
use llm::optimizer::Adam;
use llm::rng::Rng;
use llm::tokenizer::Tokenizer;
use llm::training::{self, sample_window, train_step_adam};

// ---------- Tokenizer ----------
const NUM_MERGES: usize = 8192;

// ---------- Model (v2: bigger than v1's 96/4/256/4) ----------
const CONTEXT_LEN: usize = 128;
const D_MODEL: usize = 128;
const NUM_HEADS: usize = 8; // head_dim = 16
const D_FF: usize = 512;
const NUM_LAYERS: usize = 6;
const MAX_SEQ_LEN: usize = 128; // covers CONTEXT_LEN and (prompt + GEN_TOKENS)

// ---------- Training ----------
const SEED: u64 = 42;
const PEAK_LR: f32 = 7.0e-3;
const NUM_STEPS: usize = 300_000;
const WARMUP_STEPS: usize = 3_000; // 1% absolute, fixed
const GRAD_CLIP: f32 = 1.0;

// ---------- Checkpointing ----------
const CHECKPOINT_PATH: &str = "checkpoint.bin";
const CHECKPOINT_EVERY: usize = 5_000;

// ---------- Observability ----------
const LOG_EVERY: usize = 200;
const GENERATE_EVERY: usize = 5_000;
const GEN_PROMPT: &str = "When the light of Christ first appeared";
const GEN_TOKENS: usize = 40;
const NUM_EVAL_WINDOWS: usize = 32;
const EVAL_SEED: u64 = 123;

fn main() {
  let args: Vec<String> = std::env::args().collect();
  let paths = llm::corpus::corpus_paths_from_args(&args);
  let docs = llm::corpus::read_corpus_documents(&paths).expect("read corpus documents");
  let docs_texts: Vec<&str> = docs.iter().map(|doc| doc.text.as_str()).collect();
  let ckpt_path = Path::new(CHECKPOINT_PATH);

  // ---------- Phase 1: Load checkpoint OR fresh init ----------
  let mut rng = Rng::new(SEED);
  let (mut model, mut adam, tokenizer, token_ids, start_step, eos_id) = if ckpt_path.exists() {
    eprintln!("\n=== Resume ===");
    eprintln!("loading checkpoint from {}", ckpt_path.display());
    let Checkpoint { model, adam, tokenizer } =
      checkpoint::load(ckpt_path).expect("checkpoint load failed");
    let eos_id = tokenizer
      .special_token_id("<|eos|>")
      .expect("checkpoint tokenizer missing EOS");
    let token_ids = training::encode_documents_with_eos(&tokenizer, &docs_texts, eos_id);
    let start_step = adam.t;
    eprintln!(
      "resumed at step {}: vocab={}, tokens={}",
      start_step,
      tokenizer.vocab_size(),
      token_ids.len(),
    );
    (model, adam, tokenizer, token_ids, start_step, eos_id)
  } else {
    eprintln!("\n=== Fresh run ===");
    eprintln!(
      "no checkpoint at {} — starting from scratch",
      ckpt_path.display()
    );
    let all_texts = docs_texts.join("\n");
    eprintln!(
      "training tokenizer on {} bytes with {} merges...",
      all_texts.len(),
      NUM_MERGES,
    );
    let mut tokenizer = Tokenizer::new();
    let t0 = Instant::now();
    tokenizer.train(&all_texts, NUM_MERGES);
    eprintln!("tokenizer training took {:?}", t0.elapsed());
    let eos_id = tokenizer.add_special_token("<|eos|>");
    let n_specials = tokenizer.vocab_size() - tokenizer.vocab.len();
    eprintln!(
      "vocab size: {} (256 base + {} merges + {} special)",
      tokenizer.vocab_size(),
      NUM_MERGES,
      n_specials,
    );
    let token_ids = training::encode_documents_with_eos(&tokenizer, &docs_texts, eos_id);

    let mut model = Gpt::new(
      tokenizer.vocab_size(),
      MAX_SEQ_LEN,
      D_MODEL,
      NUM_HEADS,
      D_FF,
      NUM_LAYERS,
    );
    model.randomize_weights(&mut rng);
    let adam = Adam::new(&model, 0.0);
    (model, adam, tokenizer, token_ids, 0usize, eos_id)
  };

  // ---------- Corpus inventory ----------
  // Per-doc counts come from re-encoding each doc once on its own. That
  // duplicates work, but it's tiny next to a 300k-step training loop and
  // keeps `encode_documents_with_eos` single-purpose. The gap between
  // sum(per-doc) and token_ids.len() is exactly the number of spliced
  // EOS markers (= docs.len() - 1) — handy as a built-in sanity check.
  eprintln!("\n=== Corpus inventory ===");
  let mut sum_doc_tokens = 0usize;
  for doc in &docs {
    let n = tokenizer.encode(&doc.text).len();
    sum_doc_tokens += n;
    let name = doc.path.file_name().and_then(|s| s.to_str()).unwrap_or("?");
    eprintln!("  {name:<24} {n:>10} tokens");
  }
  eprintln!(
    "  {:<24} {:>10} tokens  ({} docs, {} EOS)",
    "total",
    token_ids.len(),
    docs.len(),
    token_ids.len().saturating_sub(sum_doc_tokens),
  );

  // ---------- Phase 2: Eval windows (deterministic across resumes) ----------
  let mut eval_rng = Rng::new(EVAL_SEED);
  let eval_windows: Vec<(Vec<usize>, Vec<usize>)> = (0..NUM_EVAL_WINDOWS)
    .map(|_| {
      let offset = eval_rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
      sample_window(&token_ids, offset, CONTEXT_LEN)
    })
    .collect();

  // ---------- Phase 3: Training loop ----------
  let train_start = Instant::now();
  for step in start_step..NUM_STEPS {
    let offset = rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
    let (inputs, targets) = training::sample_window(&token_ids, offset, CONTEXT_LEN);
    adam.lr = llm::optimizer::lr_schedule(step, WARMUP_STEPS, NUM_STEPS, PEAK_LR);
    let loss = train_step_adam(&mut model, &inputs, &targets, &mut adam, GRAD_CLIP);

    if step % LOG_EVERY == 0 {
      let eval_loss: f32 = eval_windows
        .iter()
        .map(|(i, t)| cross_entropy(&model.forward(i).0, t))
        .sum::<f32>()
        / eval_windows.len() as f32;
      eprintln!(
        "step={step:>6}  loss={loss:>8.4}  eval={eval_loss:>8.4}  lr={lr:>8.6}",
        lr = adam.lr,
      );
    }

    if step % GENERATE_EVERY == 0 {
      let ids = llm::generate::generate_until_eos(
        &model,
        &tokenizer.encode(GEN_PROMPT),
        GEN_TOKENS,
        eos_id,
        &mut || rng.next_f32(),
      );
      let decoded = tokenizer.decode(&ids);
      println!("\n{}\n", String::from_utf8_lossy(&decoded));
    }

    // Periodic checkpoint. `adam.t == step + 1` here (incremented
    // inside `train_step_adam`). Keying off `adam.t` instead of `step`
    // means the cadence is preserved across resumes regardless of
    // where the previous run was killed.
    if adam.t % CHECKPOINT_EVERY == 0 {
      save_checkpoint_atomic(ckpt_path, &model, &adam, &tokenizer);
      eprintln!("[checkpoint] saved at step {}", adam.t);
    }
  }

  // Final save so a tail of < CHECKPOINT_EVERY steps isn't lost when
  // NUM_STEPS isn't a multiple of CHECKPOINT_EVERY.
  save_checkpoint_atomic(ckpt_path, &model, &adam, &tokenizer);
  eprintln!("[checkpoint] final save at step {}", adam.t);

  // ---------- Calibration / timing summary ----------
  let elapsed = train_start.elapsed();
  let secs = elapsed.as_secs_f32();
  let steps_done = (NUM_STEPS - start_step).max(1);
  let per_step_ms = (secs * 1000.0) / steps_done as f32;
  println!("\n=== timing ===");
  println!(
    "trained {steps_done} steps in {:.1}s  ({:.1} ms/step)",
    secs, per_step_ms
  );
  for hours in [4.0f32, 8.0, 10.0, 12.0, 24.0, 48.0] {
    let projected_steps = (hours * 3600.0 * 1000.0 / per_step_ms) as usize;
    println!("  -> {hours:>4.1}h projected: {projected_steps:>9} steps");
  }
}

/// Save `(model, adam, tokenizer)` to `path` atomically: write to
/// `<path>.tmp`, then rename over `path`. A SIGINT mid-write leaves
/// the live `path` untouched.
///
/// `CheckpointRef` exists only so we can serialize *references* to our
/// owned state without moving or cloning. Bincode encodes structs as a
/// flat sequence of fields in declaration order with no field names,
/// so `CheckpointRef` produces bytes byte-identical to `Checkpoint` —
/// and `checkpoint::load` reads them back into a real `Checkpoint`.
fn save_checkpoint_atomic(path: &Path, model: &Gpt, adam: &Adam, tokenizer: &Tokenizer) {
  #[derive(serde::Serialize)]
  struct CheckpointRef<'a> {
    model: &'a Gpt,
    adam: &'a Adam,
    tokenizer: &'a Tokenizer,
  }
  let tmp = path.with_extension("bin.tmp");
  let file = std::fs::File::create(&tmp).expect("create tmp checkpoint");
  let mut writer = std::io::BufWriter::new(file);
  let cp = CheckpointRef { model, adam, tokenizer };
  bincode::serialize_into(&mut writer, &cp).expect("serialize checkpoint");
  drop(writer); // flush before rename
  std::fs::rename(&tmp, path).expect("atomic rename checkpoint");
}
