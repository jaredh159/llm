// Stage 13: Train For Real (+ Stage 17 checkpoint resume + JSONL event log
// + Stage 20 held-out eval split).
//
// Usage:
//     cargo run --release --bin train -- <corpus-root>
//
// `<corpus-root>` is a directory; every `.txt` file under it (recursively)
// is one document. Files are sorted by path so document order is
// reproducible across runs and machines.
//
// Documents are split into a (training, held_out) partition by stable
// hash of relative path. ~5% of files land in held_out and are excluded
// from both training and tokenizer training — their loss measures
// generalization rather than memorization. Files under the
// FORCE_TRAIN_PREFIXES (`jason/`) always go to training: the model
// should *see* them but not be *evaluated on* them.
//
// On startup, looks for `checkpoint.bin` in the current directory:
//   - Found: load model + Adam + tokenizer + step counter + run_dir from
//     it, skip tokenizer training, resume the loop at `adam.t`, and
//     reopen the same `events.jsonl`.
//   - Missing: scan the corpus, partition, train the tokenizer on a
//     deterministic ~7MB subset of the *training* partition (BPE merges
//     converge well before the full corpus, full-corpus is wasteful),
//     build a randomized model, start at step 0.

#![allow(dead_code, unused_imports, unused_variables)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use llm::checkpoint::{self, Checkpoint};
use llm::corpus::{
  CorpusDocument, CorpusSplit, partition_held_out, read_corpus_directory,
  tokenizer_training_subset,
};
use llm::event_logger::{EventLogger, iso_now, new_run_dir};
use llm::generate::generate;
use llm::gpt::{Gpt, GptGrads};
use llm::loss::cross_entropy;
use llm::optimizer::Adam;
use llm::rng::Rng;
use llm::tokenizer::Tokenizer;
use llm::training::{self, sample_window, train_step_adam_batched};
use serde_json::{Value, json};

// ---------- Tokenizer ----------
const NUM_MERGES: usize = 8192;
// Target bytes for the tokenizer-training subset of the training
// partition. BPE merges from a representative ~5–10MB chunk match
// merges from the full corpus closely enough that paying the
// full-corpus tokenization cost is wasteful.
const TOKENIZER_SUBSET_BYTES: usize = 7_000_000;

// ---------- Held-out eval split ----------
// Percent of files held out from training and tokenizer training to
// form the held-out eval set. Chapter-grain hashing (one file ≈ one
// chapter for our corpus) is finer than whole-document but coarser
// than window-grain — finer than that risks tokenizer-training and
// eval seeing overlapping windows, defeating the point.
const HELD_OUT_PCT: u32 = 5;
// Files whose relative path starts with any of these prefixes are
// always assigned to training, regardless of hash. Use this for buckets
// you want the model to *see* but not be *evaluated on*.
const FORCE_TRAIN_PREFIXES: &[&str] = &["jason/"];

// ---------- Model (v3: bigger than v2's 128/8/512/6) ----------
//
// Capacity bump motivated by the v2 plateau: train_eval/held_out gap
// stayed at +0.05 nats (no memorization) while the loss curve flattened
// around 5.1 — a textbook capacity ceiling on ~5M params with 19M
// training tokens. v3 doubles params (~10M) and adds two layers.
const CONTEXT_LEN: usize = 128;
const D_MODEL: usize = 256;
const NUM_HEADS: usize = 8; // head_dim = 32
const D_FF: usize = 1024;
const NUM_LAYERS: usize = 8;
const MAX_SEQ_LEN: usize = 128;

// ---------- Training ----------
//
// v3.2 isolates batched gradient accumulation as a targeted hypothesis
// test against v3.1's attention entropy collapse. v3.1 (peak_lr=1e-3,
// warmup=6000, grad_clip=1.0, batch=1) plateaued at loss=5.17 with
// per-layer attention entropy collapsing to ~0 by step 10k — softmax
// saturated, pinning attention to a single position per head, and the
// network lost the ability to mix across context.
//
// The change is `BATCH_SIZE = 16`. Per-window gradients accumulate
// serially and one Adam step lands on the *mean* gradient. This shrinks
// gradient variance by √16 = 4× without changing the expected direction
// of an update. The hypothesis: stochastic noise in Q/K gradients (not
// the LR magnitude per se) was pushing pre-softmax attention scores past
// the saturation knee early in training. If true, entropy stays alive
// through the v3.1 collapse window. If false, we'll know to next try
// QK-LayerNorm or a smaller LR.
//
// PEAK_LR, GRAD_CLIP, and model shape are held fixed to isolate the
// batching variable. Step-count knobs are scaled so the run does the
// same total work as v3.1 (one v3.2 step = 16 v3.1 windows):
//   NUM_STEPS:        400_000 → 25_000   (= v3.1 windows / BATCH_SIZE)
//   WARMUP_STEPS:       6_000 →    400   (same token budget for the lr ramp)
//   LOG_EVERY:            200 →     12   (matches v3.1's log-points-per-run; ~8% eval overhead)
//   GENERATE_EVERY:     5_000 →    300
//   CHECKPOINT_EVERY:   5_000 →    300
const SEED: u64 = 42;
const BATCH_SIZE: usize = 16;
const PEAK_LR: f32 = 1.0e-3;
const NUM_STEPS: usize = 25_000;
const WARMUP_STEPS: usize = 400;
const GRAD_CLIP: f32 = 1.0;

// ---------- Checkpointing ----------
const CHECKPOINT_PATH: &str = "checkpoint.bin";
const CHECKPOINT_EVERY: usize = 300;

// ---------- Observability ----------
const LOG_EVERY: usize = 12;
const GENERATE_EVERY: usize = 300;
const GEN_PROMPT: &str = "When the light of Christ first appeared";
const GEN_TOKENS: usize = 40;
const NUM_EVAL_WINDOWS: usize = 32;
// Train-eval and held-out-eval windows use different seeds so the two
// samples aren't accidentally correlated (e.g. would both pick the
// 14th window's offset out of 32 if the underlying token streams
// happened to match in length).
const EVAL_SEED: u64 = 123;
const HELD_OUT_EVAL_SEED: u64 = 456;
const RUNS_ROOT: &str = "runs";

fn main() {
  let corpus_root = parse_corpus_root();
  let ckpt_path = Path::new(CHECKPOINT_PATH);

  // ---------- Phase 1: Scan + partition the corpus ----------
  eprintln!("\n=== Corpus scan ===");
  eprintln!("scanning {} for .txt files...", corpus_root.display());
  let docs = read_corpus_directory(&corpus_root).expect("read corpus directory");
  eprintln!("found {} files", docs.len());

  let split = partition_held_out(docs, &corpus_root, HELD_OUT_PCT, FORCE_TRAIN_PREFIXES);
  print_partition_summary(&split, &corpus_root);

  // ---------- Phase 2: Load checkpoint OR fresh init ----------
  let mut rng = Rng::new(SEED);
  let (mut model, mut adam, tokenizer, start_step, eos_id, run_dir) = if ckpt_path.exists() {
    eprintln!("\n=== Resume ===");
    eprintln!("loading checkpoint from {}", ckpt_path.display());
    let Checkpoint { model, adam, tokenizer, run_dir } =
      checkpoint::load(ckpt_path).expect("checkpoint load failed");
    let eos_id = tokenizer
      .special_token_id("<|eos|>")
      .expect("checkpoint tokenizer missing EOS");
    let start_step = adam.t;
    let run_dir = run_dir
      .map(PathBuf::from)
      .unwrap_or_else(|| new_run_dir(RUNS_ROOT));
    eprintln!(
      "resumed at step {}: vocab={}, run_dir={}",
      start_step,
      tokenizer.vocab_size(),
      run_dir.display(),
    );
    (model, adam, tokenizer, start_step, eos_id, run_dir)
  } else {
    eprintln!("\n=== Fresh run ===");
    eprintln!(
      "no checkpoint at {} — starting from scratch",
      ckpt_path.display()
    );

    // Train the tokenizer on a deterministic subset of the *training*
    // partition. Held-out files are excluded entirely so the eval signal
    // isn't contaminated by tokenizer overlap.
    let subset = tokenizer_training_subset(&split.training, &corpus_root, TOKENIZER_SUBSET_BYTES);
    let subset_bytes: usize = subset.iter().map(|d| d.text.len()).sum();
    let subset_text = subset
      .iter()
      .map(|d| d.text.as_str())
      .collect::<Vec<_>>()
      .join("\n");
    eprintln!(
      "training tokenizer on {} files / {} bytes (target {}) with {} merges...",
      subset.len(),
      subset_bytes,
      TOKENIZER_SUBSET_BYTES,
      NUM_MERGES,
    );
    let mut tokenizer = Tokenizer::new();
    let t0 = Instant::now();
    tokenizer.train(&subset_text, NUM_MERGES);
    eprintln!("tokenizer training took {:?}", t0.elapsed());
    let eos_id = tokenizer.add_special_token("<|eos|>");
    let n_specials = tokenizer.vocab_size() - tokenizer.vocab.len();
    eprintln!(
      "vocab size: {} (256 base + {} merges + {} special)",
      tokenizer.vocab_size(),
      NUM_MERGES,
      n_specials,
    );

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
    let run_dir = new_run_dir(RUNS_ROOT);
    (model, adam, tokenizer, 0usize, eos_id, run_dir)
  };

  // ---------- Phase 3: Encode partitions with EOS ----------
  let train_texts: Vec<&str> = split.training.iter().map(|d| d.text.as_str()).collect();
  let held_out_texts: Vec<&str> = split.held_out.iter().map(|d| d.text.as_str()).collect();

  let t0 = Instant::now();
  let token_ids = training::encode_documents_with_eos(&tokenizer, &train_texts, eos_id);
  eprintln!(
    "encoded training partition: {} tokens in {:?}",
    token_ids.len(),
    t0.elapsed(),
  );
  let t0 = Instant::now();
  let held_out_token_ids =
    training::encode_documents_with_eos(&tokenizer, &held_out_texts, eos_id);
  eprintln!(
    "encoded held-out partition: {} tokens in {:?}",
    held_out_token_ids.len(),
    t0.elapsed(),
  );
  assert!(
    held_out_token_ids.len() > CONTEXT_LEN + 1,
    "held-out partition is too small to sample even one window — try lowering CONTEXT_LEN or raising HELD_OUT_PCT",
  );

  // ---------- Phase 4: Open the event logger + maintain runs/latest ----------
  let mut logger = EventLogger::open(&run_dir).expect("open event logger");
  update_latest_symlink(&run_dir);

  // ---------- run_start event ----------
  let buckets_json = bucket_summary(&split, &corpus_root);
  logger.emit(json!({
    "event": "run_start",
    "ts": iso_now(),
    "run_id": run_dir.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
    "git_commit": git_short_commit(),
    "git_dirty": git_dirty(),
    "resumed_from_step": start_step,
    "config": {
      "seed": SEED,
      "num_merges": NUM_MERGES,
      "tokenizer_subset_bytes": TOKENIZER_SUBSET_BYTES,
      "held_out_pct": HELD_OUT_PCT,
      "force_train_prefixes": FORCE_TRAIN_PREFIXES,
      "context_len": CONTEXT_LEN,
      "d_model": D_MODEL,
      "num_heads": NUM_HEADS,
      "d_ff": D_FF,
      "num_layers": NUM_LAYERS,
      "max_seq_len": MAX_SEQ_LEN,
      "batch_size": BATCH_SIZE,
      "peak_lr": PEAK_LR,
      "num_steps": NUM_STEPS,
      "warmup_steps": WARMUP_STEPS,
      "grad_clip": GRAD_CLIP,
      "checkpoint_every": CHECKPOINT_EVERY,
      "log_every": LOG_EVERY,
      "generate_every": GENERATE_EVERY,
      "num_eval_windows": NUM_EVAL_WINDOWS,
      "eval_seed": EVAL_SEED,
      "held_out_eval_seed": HELD_OUT_EVAL_SEED,
    },
    "corpus": {
      "root": corpus_root.to_string_lossy(),
      "buckets": buckets_json,
      "training_docs": split.training.len(),
      "held_out_docs": split.held_out.len(),
      "training_tokens": token_ids.len(),
      "held_out_tokens": held_out_token_ids.len(),
      "vocab_size": tokenizer.vocab_size(),
      "eos_id": eos_id,
    },
  }));
  logger.flush();

  // ---------- Phase 5: Eval windows (deterministic across resumes) ----------
  let mut eval_rng = Rng::new(EVAL_SEED);
  let train_eval_windows: Vec<(Vec<usize>, Vec<usize>)> = (0..NUM_EVAL_WINDOWS)
    .map(|_| {
      let offset = eval_rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
      sample_window(&token_ids, offset, CONTEXT_LEN)
    })
    .collect();
  let mut held_out_eval_rng = Rng::new(HELD_OUT_EVAL_SEED);
  let held_out_eval_windows: Vec<(Vec<usize>, Vec<usize>)> = (0..NUM_EVAL_WINDOWS)
    .map(|_| {
      let offset = held_out_eval_rng.next_range(0, held_out_token_ids.len() - CONTEXT_LEN - 1);
      sample_window(&held_out_token_ids, offset, CONTEXT_LEN)
    })
    .collect();

  // ---------- Phase 6: Training loop ----------
  let train_start = Instant::now();
  let mut window_start = Instant::now();
  let mut last_train_eval_loss: f32 = f32::NAN;
  let mut last_held_out_eval_loss: f32 = f32::NAN;
  // One accumulator allocated for the whole run, zeroed at the top of
  // every batched step. Hoisting this avoids `Tensor::zeros` churn at
  // every step on the ~tens-of-MB parameter shapes.
  let mut grad_accumulator = GptGrads::zeros_for_adam(&model);
  let mut batch: Vec<(Vec<usize>, Vec<usize>)> = Vec::with_capacity(BATCH_SIZE);

  for step in start_step..NUM_STEPS {
    batch.clear();
    for _ in 0..BATCH_SIZE {
      let offset = rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
      batch.push(sample_window(&token_ids, offset, CONTEXT_LEN));
    }
    adam.lr = llm::optimizer::lr_schedule(step, WARMUP_STEPS, NUM_STEPS, PEAK_LR);
    let (loss, grad_norm) = train_step_adam_batched(
      &mut model,
      &batch,
      &mut grad_accumulator,
      &mut adam,
      GRAD_CLIP,
    );

    if step % LOG_EVERY == 0 && step > start_step {
      let ms_per_step = (window_start.elapsed().as_secs_f32() * 1000.0) / LOG_EVERY as f32;
      window_start = Instant::now();

      // Single forward sweep over the train-eval windows captures both
      // the loss and the per-layer attention entropy — no extra forward
      // pass needed for the diagnostic.
      let (train_eval_loss, attention_entropy_per_layer) =
        mean_loss_and_entropy(&model, &train_eval_windows);
      let held_out_eval_loss = mean_loss(&model, &held_out_eval_windows);
      last_train_eval_loss = train_eval_loss;
      last_held_out_eval_loss = held_out_eval_loss;

      let gap = held_out_eval_loss - train_eval_loss;
      eprintln!(
        "step={step:>6}  loss={loss:>7.4}  train_eval={train_eval_loss:>6.3}  held_out={held_out_eval_loss:>6.3}  gap={gap:>+5.3}  lr={lr:>8.6}  gn={gn:>5.2}",
        lr = adam.lr,
        gn = grad_norm,
      );
      logger.emit(json!({
        "event": "train_step",
        "step": step,
        "loss": loss,
        "lr": adam.lr,
        "grad_norm": grad_norm,
        "grad_clipped": grad_norm > GRAD_CLIP,
        "ms_per_step": ms_per_step,
      }));
      logger.emit(json!({
        "event": "eval",
        "step": step,
        "train_eval_loss": train_eval_loss,
        "held_out_eval_loss": held_out_eval_loss,
        "attention_entropy_per_layer": attention_entropy_per_layer,
      }));
      logger.flush();
    }

    if step % GENERATE_EVERY == 0 {
      let prompt_ids = tokenizer.encode(GEN_PROMPT);
      let ids = llm::generate::generate_until_eos(
        &model,
        &prompt_ids,
        GEN_TOKENS,
        eos_id,
        &mut || rng.next_f32(),
      );
      let decoded = tokenizer.decode(&ids);
      let completion = String::from_utf8_lossy(&decoded).into_owned();
      println!("\n{completion}\n");

      let stopped_on_eos = ids.last() == Some(&eos_id);
      let new_tokens = ids.len().saturating_sub(prompt_ids.len());
      logger.emit(json!({
        "event": "sample",
        "step": step,
        "prompt": GEN_PROMPT,
        "completion": completion,
        "num_tokens": new_tokens,
        "stopped_on_eos": stopped_on_eos,
      }));
      logger.flush();
    }

    if adam.t % CHECKPOINT_EVERY == 0 {
      save_checkpoint_atomic(ckpt_path, &model, &adam, &tokenizer, &run_dir);
      let size_bytes = std::fs::metadata(ckpt_path).map(|m| m.len()).unwrap_or(0);
      logger.emit(json!({
        "event": "checkpoint",
        "step": adam.t,
        "path": CHECKPOINT_PATH,
        "size_bytes": size_bytes,
      }));
      logger.flush();
      eprintln!("[checkpoint] saved at step {}", adam.t);
    }
  }

  save_checkpoint_atomic(ckpt_path, &model, &adam, &tokenizer, &run_dir);
  eprintln!("[checkpoint] final save at step {}", adam.t);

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

  logger.emit(json!({
    "event": "run_end",
    "step": adam.t,
    "reason": "completed",
    "final_train_loss": last_train_eval_loss,
    "final_held_out_eval_loss": last_held_out_eval_loss,
    "ms_per_step_avg": per_step_ms,
  }));
  logger.flush();
}

/// Cross-entropy averaged over a fixed window set. Used for both the
/// train-eval and held-out-eval pulls — the only thing that differs is
/// which window set is passed in.
fn mean_loss(model: &Gpt, windows: &[(Vec<usize>, Vec<usize>)]) -> f32 {
  windows
    .iter()
    .map(|(i, t)| cross_entropy(&model.forward(i).0, t))
    .sum::<f32>()
    / windows.len() as f32
}

/// Loss and per-layer mean attention entropy in a single forward sweep.
///
/// For each window: forward → loss + `cache.attn_mean_entropy_per_layer()`.
/// Across the batch: mean of losses, element-wise mean of entropy
/// vectors. Output: `(mean_loss, [layer0_entropy, layer1_entropy, ...])`.
fn mean_loss_and_entropy(
  model: &Gpt,
  windows: &[(Vec<usize>, Vec<usize>)],
) -> (f32, Vec<f32>) {
  let mut total_loss = 0.0f32;
  let mut entropy_acc: Vec<f32> = Vec::new();
  for (inputs, targets) in windows {
    let (logits, cache) = model.forward(inputs);
    total_loss += cross_entropy(&logits, targets);
    let layer_ent = cache.attn_mean_entropy_per_layer();
    if entropy_acc.is_empty() {
      entropy_acc = layer_ent;
    } else {
      for (acc, e) in entropy_acc.iter_mut().zip(layer_ent.iter()) {
        *acc += *e;
      }
    }
  }
  let n = windows.len() as f32;
  for e in entropy_acc.iter_mut() {
    *e /= n;
  }
  (total_loss / n, entropy_acc)
}

/// Single positional argument: the corpus root directory. Errors loud
/// if it's missing — bad CLI input shouldn't silently fall back to a
/// "default" corpus and produce a weeks-long training run on the wrong
/// data.
fn parse_corpus_root() -> PathBuf {
  let args: Vec<String> = std::env::args().collect();
  if args.len() < 2 {
    eprintln!("usage: {} <corpus-root>", args[0]);
    eprintln!("  <corpus-root> is a directory; .txt files under it (recursively)");
    eprintln!("  are the training corpus.");
    std::process::exit(2);
  }
  let root = PathBuf::from(&args[1]);
  assert!(
    root.is_dir(),
    "corpus root {} is not a directory",
    root.display(),
  );
  root
}

/// Per-bucket counts as a sorted map. "Bucket" = first path component
/// relative to the corpus root (e.g. `flp`, `kjv`, `jason`). Used by
/// both the eprintln summary and the JSON `run_start.corpus.buckets`.
fn bucket_counts(split: &CorpusSplit, root: &Path) -> std::collections::BTreeMap<String, (usize, usize)> {
  use std::collections::BTreeMap;
  let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
  for doc in &split.training {
    counts.entry(top_bucket(&doc.path, root)).or_default().0 += 1;
  }
  for doc in &split.held_out {
    counts.entry(top_bucket(&doc.path, root)).or_default().1 += 1;
  }
  counts
}

fn print_partition_summary(split: &CorpusSplit, root: &Path) {
  eprintln!("\n=== Partition summary ===");
  eprintln!("  {:<10}  {:>10}  {:>10}", "bucket", "train", "held-out");
  for (bucket, (t, h)) in bucket_counts(split, root) {
    let suffix = if FORCE_TRAIN_PREFIXES
      .iter()
      .any(|p| bucket.as_str() == p.trim_end_matches('/'))
    {
      "  (force-train)"
    } else {
      ""
    };
    eprintln!("  {bucket:<10}  {t:>10}  {h:>10}{suffix}");
  }
  eprintln!(
    "  {:<10}  {:>10}  {:>10}",
    "total",
    split.training.len(),
    split.held_out.len(),
  );
}

/// First path component relative to `root`. Falls back to "(root)" for
/// loose top-level files. Cheap classifier for "what bucket is this in".
fn top_bucket(path: &Path, root: &Path) -> String {
  path
    .strip_prefix(root)
    .ok()
    .and_then(|rel| rel.components().next())
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .unwrap_or_else(|| "(root)".to_string())
}

/// Per-bucket counts as a JSON object for `run_start.corpus.buckets`.
fn bucket_summary(split: &CorpusSplit, root: &Path) -> Value {
  let mut out = serde_json::Map::new();
  for (bucket, (t, h)) in bucket_counts(split, root) {
    out.insert(bucket, json!({ "training_docs": t, "held_out_docs": h }));
  }
  Value::Object(out)
}

fn save_checkpoint_atomic(
  path: &Path,
  model: &Gpt,
  adam: &Adam,
  tokenizer: &Tokenizer,
  run_dir: &Path,
) {
  #[derive(serde::Serialize)]
  struct CheckpointRef<'a> {
    model: &'a Gpt,
    adam: &'a Adam,
    tokenizer: &'a Tokenizer,
    run_dir: Option<String>,
  }
  let tmp = path.with_extension("bin.tmp");
  let file = std::fs::File::create(&tmp).expect("create tmp checkpoint");
  let mut writer = std::io::BufWriter::new(file);
  let cp = CheckpointRef {
    model,
    adam,
    tokenizer,
    run_dir: Some(run_dir.to_string_lossy().into_owned()),
  };
  bincode::serialize_into(&mut writer, &cp).expect("serialize checkpoint");
  drop(writer);
  std::fs::rename(&tmp, path).expect("atomic rename checkpoint");
}

fn update_latest_symlink(run_dir: &Path) {
  let latest = Path::new(RUNS_ROOT).join("latest");
  let _ = std::fs::remove_file(&latest);
  let target = run_dir.file_name().unwrap_or_default();
  #[cfg(unix)]
  let _ = std::os::unix::fs::symlink(target, &latest);
  #[cfg(windows)]
  let _ = std::os::windows::fs::symlink_dir(target, &latest);
}

fn git_short_commit() -> String {
  std::process::Command::new("git")
    .args(["rev-parse", "--short", "HEAD"])
    .output()
    .ok()
    .and_then(|o| String::from_utf8(o.stdout).ok())
    .map(|s| s.trim().to_string())
    .unwrap_or_default()
}

fn git_dirty() -> bool {
  std::process::Command::new("git")
    .args(["status", "--porcelain"])
    .output()
    .ok()
    .map(|o| !o.stdout.is_empty())
    .unwrap_or(false)
}
