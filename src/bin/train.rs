// Stage 13: Train For Real (+ Stage 17 checkpoint resume + JSONL event log).
//
// On startup, looks for `checkpoint.bin` in the current directory:
//   - Found: load model + Adam + tokenizer + step counter + run_dir from
//     it, skip tokenizer training, resume the loop at `adam.t`, and
//     reopen the same `events.jsonl` so the loss curve stays continuous.
//   - Missing: train the tokenizer fresh, build a randomized model,
//     start at step 0, pick a fresh run dir under `runs/`.
//
// Saves a checkpoint every CHECKPOINT_EVERY steps (and once at end).
// Writes are atomic — write `checkpoint.bin.tmp`, then rename over
// `checkpoint.bin` — so a SIGINT mid-write never corrupts the live
// file. Delete `checkpoint.bin` between runs to start fresh.
//
// Every LOG_EVERY steps emits a `train_step` + `eval` event into the
// run's `events.jsonl`. The static dashboard at
// `claude-explore/dashboard/` polls the file every few seconds.
//
// Usage:
//     cargo run --release --bin train -- [path-to-corpus]
//
// Defaults to `fox.txt` if no path is provided.

#![allow(dead_code, unused_imports, unused_variables)]

use std::path::{Path, PathBuf};
use std::time::Instant;

use llm::checkpoint::{self, Checkpoint};
use llm::event_logger::{EventLogger, iso_now, new_run_dir};
use llm::generate::generate;
use llm::gpt::Gpt;
use llm::loss::cross_entropy;
use llm::optimizer::Adam;
use llm::rng::Rng;
use llm::tokenizer::Tokenizer;
use llm::training::{self, sample_window, train_step_adam};
use serde_json::{Value, json};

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
const RUNS_ROOT: &str = "runs";

fn main() {
  let args: Vec<String> = std::env::args().collect();
  let paths = llm::corpus::corpus_paths_from_args(&args);
  let docs = llm::corpus::read_corpus_documents(&paths).expect("read corpus documents");
  let docs_texts: Vec<&str> = docs.iter().map(|doc| doc.text.as_str()).collect();
  let ckpt_path = Path::new(CHECKPOINT_PATH);

  // ---------- Phase 1: Load checkpoint OR fresh init ----------
  let mut rng = Rng::new(SEED);
  let (mut model, mut adam, tokenizer, token_ids, start_step, eos_id, run_dir) =
    if ckpt_path.exists() {
      eprintln!("\n=== Resume ===");
      eprintln!("loading checkpoint from {}", ckpt_path.display());
      let Checkpoint { model, adam, tokenizer, run_dir } =
        checkpoint::load(ckpt_path).expect("checkpoint load failed");
      let eos_id = tokenizer
        .special_token_id("<|eos|>")
        .expect("checkpoint tokenizer missing EOS");
      let token_ids = training::encode_documents_with_eos(&tokenizer, &docs_texts, eos_id);
      let start_step = adam.t;
      // If the checkpoint carries a run_dir, reopen the same events.jsonl so
      // the trajectory stays continuous across resumes. Otherwise (older
      // checkpoint, or first run after this stage landed), pick a new one.
      let run_dir = run_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| new_run_dir(RUNS_ROOT));
      eprintln!(
        "resumed at step {}: vocab={}, tokens={}, run_dir={}",
        start_step,
        tokenizer.vocab_size(),
        token_ids.len(),
        run_dir.display(),
      );
      (model, adam, tokenizer, token_ids, start_step, eos_id, run_dir)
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
      let run_dir = new_run_dir(RUNS_ROOT);
      (model, adam, tokenizer, token_ids, 0usize, eos_id, run_dir)
    };

  // ---------- Open the event logger + maintain runs/latest symlink ----------
  let mut logger = EventLogger::open(&run_dir).expect("open event logger");
  update_latest_symlink(&run_dir);

  // ---------- Corpus inventory ----------
  // Per-doc counts come from re-encoding each doc once on its own. That
  // duplicates work, but it's tiny next to a 300k-step training loop and
  // keeps `encode_documents_with_eos` single-purpose. The gap between
  // sum(per-doc) and token_ids.len() is exactly the number of spliced
  // EOS markers (= docs.len() - 1) — handy as a built-in sanity check.
  eprintln!("\n=== Corpus inventory ===");
  let per_doc: Vec<(String, usize, usize)> = docs
    .iter()
    .map(|doc| {
      let n = tokenizer.encode(&doc.text).len();
      let path = doc.path.to_string_lossy().into_owned();
      (path, doc.text.len(), n)
    })
    .collect();
  let mut sum_doc_tokens = 0usize;
  for (path, _bytes, n) in &per_doc {
    sum_doc_tokens += n;
    let name = Path::new(path).file_name().and_then(|s| s.to_str()).unwrap_or("?");
    eprintln!("  {name:<24} {n:>10} tokens");
  }
  eprintln!(
    "  {:<24} {:>10} tokens  ({} docs, {} EOS)",
    "total",
    token_ids.len(),
    docs.len(),
    token_ids.len().saturating_sub(sum_doc_tokens),
  );

  // ---------- run_start event ----------
  let docs_json: Vec<Value> = per_doc
    .iter()
    .map(|(p, b, n)| json!({ "path": p, "bytes": b, "tokens": n }))
    .collect();
  let paths_json: Vec<String> = per_doc.iter().map(|(p, _, _)| p.clone()).collect();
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
      "context_len": CONTEXT_LEN,
      "d_model": D_MODEL,
      "num_heads": NUM_HEADS,
      "d_ff": D_FF,
      "num_layers": NUM_LAYERS,
      "max_seq_len": MAX_SEQ_LEN,
      "peak_lr": PEAK_LR,
      "num_steps": NUM_STEPS,
      "warmup_steps": WARMUP_STEPS,
      "grad_clip": GRAD_CLIP,
      "checkpoint_every": CHECKPOINT_EVERY,
      "log_every": LOG_EVERY,
      "generate_every": GENERATE_EVERY,
      "num_eval_windows": NUM_EVAL_WINDOWS,
      "eval_seed": EVAL_SEED,
    },
    "corpus": {
      "paths": paths_json,
      "docs": docs_json,
      "total_tokens": token_ids.len(),
      "vocab_size": tokenizer.vocab_size(),
      "eos_id": eos_id,
      // Stage 20 will populate: "held_out_tokens": ...,
    },
  }));
  logger.flush();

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
  // ms/step is computed over each LOG_EVERY-sized window (local rate, not
  // cumulative — local rate is what reveals slowdowns).
  let mut window_start = Instant::now();
  // Tracked across the loop so `run_end` carries the most recent eval
  // numbers without an extra forward pass.
  let mut last_train_eval_loss: f32 = f32::NAN;

  for step in start_step..NUM_STEPS {
    let offset = rng.next_range(0, token_ids.len() - CONTEXT_LEN - 1);
    let (inputs, targets) = training::sample_window(&token_ids, offset, CONTEXT_LEN);
    adam.lr = llm::optimizer::lr_schedule(step, WARMUP_STEPS, NUM_STEPS, PEAK_LR);
    let (loss, grad_norm) = train_step_adam(&mut model, &inputs, &targets, &mut adam, GRAD_CLIP);

    // Log/eval block. `step > start_step` skips the bootstrap iteration
    // so ms_per_step is computed over a real LOG_EVERY-sized window
    // (computing it from a near-zero elapsed time on the first iter
    // produces a nonsense leading data point).
    if step % LOG_EVERY == 0 && step > start_step {
      let ms_per_step = (window_start.elapsed().as_secs_f32() * 1000.0) / LOG_EVERY as f32;
      window_start = Instant::now();

      let eval_loss: f32 = eval_windows
        .iter()
        .map(|(i, t)| cross_entropy(&model.forward(i).0, t))
        .sum::<f32>()
        / eval_windows.len() as f32;
      last_train_eval_loss = eval_loss;

      eprintln!(
        "step={step:>6}  loss={loss:>8.4}  eval={eval_loss:>8.4}  lr={lr:>8.6}  gn={gn:>5.2}",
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
        "train_eval_loss": eval_loss,
        // Stage 20: split a held-out chapter set out of the corpus and
        // compute a parallel eval loss here. Until then, mirror the
        // train-eval loss so the dashboard renders a single line.
        "held_out_eval_loss": eval_loss,
        // Stage 21: per-layer mean attention entropy averaged over the
        // eval batch. Empty Vec until the helper lands.
        "attention_entropy_per_layer": Vec::<f32>::new(),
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

    // Periodic checkpoint. `adam.t == step + 1` here (incremented
    // inside `train_step_adam`). Keying off `adam.t` instead of `step`
    // means the cadence is preserved across resumes regardless of
    // where the previous run was killed.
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

  // Final save so a tail of < CHECKPOINT_EVERY steps isn't lost when
  // NUM_STEPS isn't a multiple of CHECKPOINT_EVERY.
  save_checkpoint_atomic(ckpt_path, &model, &adam, &tokenizer, &run_dir);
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

  // ---------- run_end event (graceful exit only) ----------
  logger.emit(json!({
    "event": "run_end",
    "step": adam.t,
    "reason": "completed",
    "final_train_loss": last_train_eval_loss,
    "final_held_out_eval_loss": last_train_eval_loss,
    "ms_per_step_avg": per_step_ms,
  }));
  logger.flush();
}

/// Save `(model, adam, tokenizer, run_dir)` to `path` atomically: write to
/// `<path>.tmp`, then rename over `path`. A SIGINT mid-write leaves
/// the live `path` untouched.
///
/// `CheckpointRef` exists only so we can serialize *references* to our
/// owned state without moving or cloning. Bincode encodes structs as a
/// flat sequence of fields in declaration order with no field names,
/// so `CheckpointRef`'s field set/order must match `Checkpoint` exactly
/// — and `checkpoint::load` reads the bytes back into a real `Checkpoint`.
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
  drop(writer); // flush before rename
  std::fs::rename(&tmp, path).expect("atomic rename checkpoint");
}

/// Refresh `runs/latest` to point at `run_dir`. Best-effort — if the
/// symlink can't be created (Windows without dev-mode, exotic FS), the
/// dashboard can still be pointed at the run dir explicitly.
fn update_latest_symlink(run_dir: &Path) {
  let latest = Path::new(RUNS_ROOT).join("latest");
  let _ = std::fs::remove_file(&latest);
  let target = run_dir.file_name().unwrap_or_default();
  #[cfg(unix)]
  let _ = std::os::unix::fs::symlink(target, &latest);
  #[cfg(windows)]
  let _ = std::os::windows::fs::symlink_dir(target, &latest);
}

/// Best-effort short git SHA for the `run_start.git_commit` field.
/// Empty string if we're outside a repo or `git` is missing.
fn git_short_commit() -> String {
  std::process::Command::new("git")
    .args(["rev-parse", "--short", "HEAD"])
    .output()
    .ok()
    .and_then(|o| String::from_utf8(o.stdout).ok())
    .map(|s| s.trim().to_string())
    .unwrap_or_default()
}

/// Best-effort dirty-tree flag for the `run_start.git_dirty` field.
/// Captures uncommitted edits at run time so post-hoc analysis can tell
/// whether the run reflects exactly the recorded SHA or something extra.
fn git_dirty() -> bool {
  std::process::Command::new("git")
    .args(["status", "--porcelain"])
    .output()
    .ok()
    .map(|o| !o.stdout.is_empty())
    .unwrap_or(false)
}
