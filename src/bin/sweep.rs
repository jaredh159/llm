// Hyperparameter sweep harness.
//
// Runs a hard-coded list of `RunConfig`s sequentially against `turford.txt`
// and dumps per-run data + a summary leaderboard under:
//
//     sweeps/<timestamp>/
//       summary.csv
//       summary.md
//       runs/<NNN>_<label>/
//         config.json
//         loss.csv
//         sample.txt
//
// The plan is one-factor-at-a-time (OFAT) around a baseline, plus a small
// LR x D_MODEL grid. Tokenizer training is cached by NUM_MERGES so runs
// that only vary model/training hyperparameters don't retrain BPE.
//
// Usage:
//     cargo run --release --bin sweep

#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use llm::generate::generate;
use llm::gpt::Gpt;
use llm::loss::cross_entropy;
use llm::rng::Rng;
use llm::tokenizer::Tokenizer;
use llm::training::{self, sample_window};

// ---- fixed across every run ----
const CORPUS_PATH: &str = "turford.txt";
const LOG_EVERY: usize = 50;
const NUM_EVAL_WINDOWS: usize = 8;
const EVAL_SEED: u64 = 123;
const GEN_PROMPT: &str = "Jesus tells us";
const GEN_TOKENS: usize = 20;

#[derive(Clone, Debug)]
struct RunConfig {
  label: String,
  num_merges: usize,
  context_len: usize,
  d_model: usize,
  num_heads: usize,
  d_ff: usize,
  num_layers: usize,
  peak_lr: f32,
  num_steps: usize,
  warmup_frac: f32,
  seed: u64,
}

impl RunConfig {
  fn baseline() -> Self {
    RunConfig {
      label: "baseline".into(),
      num_merges: 2048,
      context_len: 32,
      d_model: 64,
      num_heads: 4,
      d_ff: 128,
      num_layers: 4,
      peak_lr: 5.0e-3,
      num_steps: 2000,
      warmup_frac: 0.1,
      seed: 42,
    }
  }

  fn max_seq_len(&self) -> usize {
    // must cover CONTEXT_LEN and (prompt + GEN_TOKENS); use 64 as a floor
    let prompt_ceiling = 48usize; // GEN_PROMPT encodes to well under this
    self.context_len.max(prompt_ceiling + GEN_TOKENS).max(64)
  }

  fn warmup_steps(&self) -> usize {
    ((self.num_steps as f32) * self.warmup_frac) as usize
  }

  /// Stable fingerprint for deduping near-identical configs across sweeps.
  fn fingerprint(&self) -> String {
    format!(
      "m{}|c{}|d{}|h{}|f{}|l{}|lr{:.6e}|s{}|w{:.3}|seed{}",
      self.num_merges,
      self.context_len,
      self.d_model,
      self.num_heads,
      self.d_ff,
      self.num_layers,
      self.peak_lr,
      self.num_steps,
      self.warmup_frac,
      self.seed,
    )
  }

  fn to_json(&self) -> String {
    format!(
      "{{\n  \"label\": \"{}\",\n  \"num_merges\": {},\n  \"context_len\": {},\n  \"d_model\": {},\n  \"num_heads\": {},\n  \"d_ff\": {},\n  \"num_layers\": {},\n  \"peak_lr\": {},\n  \"num_steps\": {},\n  \"warmup_frac\": {},\n  \"warmup_steps\": {},\n  \"max_seq_len\": {},\n  \"seed\": {}\n}}\n",
      self.label,
      self.num_merges,
      self.context_len,
      self.d_model,
      self.num_heads,
      self.d_ff,
      self.num_layers,
      self.peak_lr,
      self.num_steps,
      self.warmup_frac,
      self.warmup_steps(),
      self.max_seq_len(),
      self.seed,
    )
  }
}

struct RunResult {
  final_train_loss: f32,
  final_eval_loss: f32,
  best_eval_loss: f32,
  best_eval_step: usize,
  wall_clock_secs: f32,
  curve: Vec<(usize, f32, f32, f32)>, // (step, train_loss, eval_loss, lr)
  sample: String,
  tokens_in_corpus: usize,
  vocab_size: usize,
}

fn build_sweep() -> Vec<RunConfig> {
  let mut cfgs: Vec<RunConfig> = Vec::new();
  let base = RunConfig::baseline();
  cfgs.push(base.clone());

  // --- NUM_MERGES sweep ---
  for m in [256usize, 512, 1024, 4096] {
    let mut c = base.clone();
    c.num_merges = m;
    c.label = format!("merges_{m}");
    cfgs.push(c);
  }

  // --- CONTEXT_LEN sweep ---
  for ctx in [16usize, 64, 128] {
    let mut c = base.clone();
    c.context_len = ctx;
    c.label = format!("ctx_{ctx}");
    cfgs.push(c);
  }

  // --- D_MODEL sweep (keep NUM_HEADS dividing D_MODEL) ---
  for (d, h) in [(32usize, 4usize), (96, 4), (128, 8)] {
    let mut c = base.clone();
    c.d_model = d;
    c.num_heads = h;
    c.label = format!("dmodel_{d}_h{h}");
    cfgs.push(c);
  }

  // --- NUM_HEADS sweep (d_model fixed at 64 so they all divide) ---
  for h in [1usize, 2, 8] {
    let mut c = base.clone();
    c.num_heads = h;
    c.label = format!("heads_{h}");
    cfgs.push(c);
  }

  // --- NUM_LAYERS sweep ---
  for n in [2usize, 3, 6] {
    let mut c = base.clone();
    c.num_layers = n;
    c.label = format!("layers_{n}");
    cfgs.push(c);
  }

  // --- D_FF sweep ---
  for f in [64usize, 256, 512] {
    let mut c = base.clone();
    c.d_ff = f;
    c.label = format!("dff_{f}");
    cfgs.push(c);
  }

  // --- PEAK_LR sweep ---
  for lr in [1.0e-4f32, 5.0e-4, 1.0e-3, 3.0e-3, 1.0e-2] {
    let mut c = base.clone();
    c.peak_lr = lr;
    c.label = format!("lr_{lr:.0e}");
    cfgs.push(c);
  }

  // --- WARMUP_FRAC sweep ---
  for w in [0.0f32, 0.05, 0.2] {
    let mut c = base.clone();
    c.warmup_frac = w;
    c.label = format!("warmup_{:.2}", w);
    cfgs.push(c);
  }

  // --- small LR x D_MODEL grid (2-axis interaction probe) ---
  for lr in [5.0e-4f32, 3.0e-3, 1.0e-2] {
    for (d, h) in [(32usize, 4usize), (128, 8)] {
      let mut c = base.clone();
      c.peak_lr = lr;
      c.d_model = d;
      c.num_heads = h;
      c.label = format!("grid_lr{lr:.0e}_d{d}");
      cfgs.push(c);
    }
  }

  // --- longer-run bonus: best-known baseline shape, more steps ---
  {
    let mut c = base.clone();
    c.num_steps = 5000;
    c.label = "baseline_5000steps".into();
    cfgs.push(c);
  }

  // dedupe by fingerprint, preserving order
  let mut seen: HashMap<String, ()> = HashMap::new();
  cfgs
    .into_iter()
    .filter(|c| seen.insert(c.fingerprint(), ()).is_none())
    .collect()
}

fn run_one(cfg: &RunConfig, tokenizer: &Tokenizer, token_ids: &[usize]) -> RunResult {
  let vocab_size = tokenizer.vocab_size();
  let max_seq_len = cfg.max_seq_len();

  let mut model = Gpt::new(
    vocab_size,
    max_seq_len,
    cfg.d_model,
    cfg.num_heads,
    cfg.d_ff,
    cfg.num_layers,
  );
  let mut rng = Rng::new(cfg.seed);
  model.randomize_weights(&mut rng);
  let mut adam = llm::optimizer::Adam::new(&model, 0.0);

  let mut eval_rng = Rng::new(EVAL_SEED);
  let eval_windows: Vec<(Vec<usize>, Vec<usize>)> = (0..NUM_EVAL_WINDOWS)
    .map(|_| {
      let offset = eval_rng.next_range(0, token_ids.len() - cfg.context_len - 1);
      sample_window(token_ids, offset, cfg.context_len)
    })
    .collect();

  let warmup = cfg.warmup_steps();
  let mut curve: Vec<(usize, f32, f32, f32)> = Vec::new();
  let mut best_eval = f32::INFINITY;
  let mut best_eval_step = 0usize;
  let mut last_train_loss = f32::NAN;
  let start = Instant::now();

  for step in 0..cfg.num_steps {
    let offset = rng.next_range(0, token_ids.len() - cfg.context_len - 1);
    let (inputs, targets) = sample_window(token_ids, offset, cfg.context_len);
    adam.lr = llm::optimizer::lr_schedule(step, warmup, cfg.num_steps, cfg.peak_lr);
    let (loss, _grad_norm) = training::train_step_adam(&mut model, &inputs, &targets, &mut adam, 1.0);
    last_train_loss = loss;

    if step % LOG_EVERY == 0 || step + 1 == cfg.num_steps {
      let eval_loss: f32 = eval_windows
        .iter()
        .map(|(i, t)| cross_entropy(&model.forward(i).0, t))
        .sum::<f32>()
        / eval_windows.len() as f32;
      if eval_loss < best_eval {
        best_eval = eval_loss;
        best_eval_step = step;
      }
      curve.push((step, loss, eval_loss, adam.lr));
    }
  }

  // final eval + sample
  let final_eval_loss: f32 = eval_windows
    .iter()
    .map(|(i, t)| cross_entropy(&model.forward(i).0, t))
    .sum::<f32>()
    / eval_windows.len() as f32;
  if final_eval_loss < best_eval {
    best_eval = final_eval_loss;
    best_eval_step = cfg.num_steps;
  }

  let gen_ids = generate(
    &model,
    &tokenizer.encode(GEN_PROMPT),
    GEN_TOKENS,
    &mut || rng.next_f32(),
  );
  let decoded = tokenizer.decode(&gen_ids);
  let sample = String::from_utf8_lossy(&decoded).into_owned();

  RunResult {
    final_train_loss: last_train_loss,
    final_eval_loss,
    best_eval_loss: best_eval,
    best_eval_step,
    wall_clock_secs: start.elapsed().as_secs_f32(),
    curve,
    sample,
    tokens_in_corpus: token_ids.len(),
    vocab_size,
  }
}

fn write_run_files(dir: &Path, cfg: &RunConfig, result: &RunResult) -> std::io::Result<()> {
  fs::create_dir_all(dir)?;

  let mut cfg_file = fs::File::create(dir.join("config.json"))?;
  cfg_file.write_all(cfg.to_json().as_bytes())?;

  let mut curve_file = fs::File::create(dir.join("loss.csv"))?;
  writeln!(curve_file, "step,train_loss,eval_loss,lr")?;
  for (step, train, eval_loss, lr) in &result.curve {
    writeln!(curve_file, "{step},{train:.6},{eval_loss:.6},{lr:.6e}")?;
  }

  let mut sample_file = fs::File::create(dir.join("sample.txt"))?;
  writeln!(sample_file, "prompt: {GEN_PROMPT}")?;
  writeln!(sample_file, "---")?;
  sample_file.write_all(result.sample.as_bytes())?;
  writeln!(sample_file)?;

  Ok(())
}

fn append_summary_row(
  path: &Path,
  run_id: usize,
  cfg: &RunConfig,
  result: &RunResult,
) -> std::io::Result<()> {
  let needs_header = !path.exists();
  let mut f = fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(path)?;
  if needs_header {
    writeln!(
      f,
      "run_id,label,num_merges,context_len,d_model,num_heads,d_ff,num_layers,peak_lr,num_steps,warmup_frac,seed,vocab_size,tokens_in_corpus,final_train_loss,final_eval_loss,best_eval_loss,best_eval_step,wall_clock_secs"
    )?;
  }
  writeln!(
    f,
    "{run_id:03},{label},{m},{c},{d},{h},{ff},{l},{lr:.6e},{s},{w},{seed},{vs},{tok},{ftl:.6},{fel:.6},{bel:.6},{bes},{wc:.2}",
    label = cfg.label,
    m = cfg.num_merges,
    c = cfg.context_len,
    d = cfg.d_model,
    h = cfg.num_heads,
    ff = cfg.d_ff,
    l = cfg.num_layers,
    lr = cfg.peak_lr,
    s = cfg.num_steps,
    w = cfg.warmup_frac,
    seed = cfg.seed,
    vs = result.vocab_size,
    tok = result.tokens_in_corpus,
    ftl = result.final_train_loss,
    fel = result.final_eval_loss,
    bel = result.best_eval_loss,
    bes = result.best_eval_step,
    wc = result.wall_clock_secs,
  )?;
  Ok(())
}

fn rewrite_leaderboard(path: &Path, rows: &[(usize, RunConfig, RunResult)]) -> std::io::Result<()> {
  let mut sorted: Vec<&(usize, RunConfig, RunResult)> = rows.iter().collect();
  sorted.sort_by(|a, b| {
    a.2
      .best_eval_loss
      .partial_cmp(&b.2.best_eval_loss)
      .unwrap_or(std::cmp::Ordering::Equal)
  });

  let mut f = fs::File::create(path)?;
  writeln!(f, "# Sweep leaderboard\n")?;
  writeln!(
    f,
    "Sorted by **best_eval_loss** (lower is better). {} runs completed.\n",
    rows.len()
  )?;
  writeln!(
    f,
    "| rank | run_id | label | best_eval | final_eval | step@best | lr | d_model/h | layers | d_ff | ctx | merges | warmup | steps | secs |"
  )?;
  writeln!(
    f,
    "|-----:|:------:|:------|----------:|-----------:|----------:|:---|:---------:|------:|----:|---:|------:|------:|------:|-----:|"
  )?;
  for (rank, (id, cfg, r)) in sorted.iter().enumerate() {
    writeln!(
      f,
      "| {} | {:03} | {} | {:.4} | {:.4} | {} | {:.0e} | {}/{} | {} | {} | {} | {} | {:.2} | {} | {:.1} |",
      rank + 1,
      id,
      cfg.label,
      r.best_eval_loss,
      r.final_eval_loss,
      r.best_eval_step,
      cfg.peak_lr,
      cfg.d_model,
      cfg.num_heads,
      cfg.num_layers,
      cfg.d_ff,
      cfg.context_len,
      cfg.num_merges,
      cfg.warmup_frac,
      cfg.num_steps,
      r.wall_clock_secs,
    )?;
  }
  Ok(())
}

fn main() {
  let text = fs::read_to_string(CORPUS_PATH).expect("could not read corpus");
  println!("corpus: {} bytes", text.len());

  let full = build_sweep();
  let cfgs: Vec<RunConfig> = if let Ok(v) = std::env::var("SWEEP_SMOKE") {
    // SWEEP_SMOKE=<N> shrinks to the first N configs with num_steps=40 each,
    // for a quick end-to-end harness sanity check.
    let n: usize = v.parse().unwrap_or(2);
    full
      .into_iter()
      .take(n)
      .map(|mut c| {
        c.num_steps = 40;
        c.num_merges = c.num_merges.min(128);
        c
      })
      .collect()
  } else {
    full
  };
  println!("sweep: {} unique configs queued", cfgs.len());

  // Group configs by num_merges so we train each tokenizer once.
  let mut merge_groups: Vec<usize> = cfgs.iter().map(|c| c.num_merges).collect();
  merge_groups.sort_unstable();
  merge_groups.dedup();
  println!("distinct tokenizers to train: {}", merge_groups.len());

  // Output directory
  let ts = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.as_secs())
    .unwrap_or(0);
  let out_root = PathBuf::from(format!("sweeps/{}", ts));
  fs::create_dir_all(out_root.join("runs")).expect("could not create out dir");
  println!("writing to: {}", out_root.display());

  // Build + cache tokenizers keyed by num_merges
  let mut tokenizer_cache: HashMap<usize, (Tokenizer, Vec<usize>)> = HashMap::new();
  for &m in &merge_groups {
    println!("\n[tokenizer] training with {m} merges...");
    let t0 = Instant::now();
    let mut tk = Tokenizer::new();
    tk.train(&text, m);
    let ids = tk.encode(&text);
    println!(
      "[tokenizer] m={m}: vocab={}, tokens={}, took {:?}",
      tk.vocab_size(),
      ids.len(),
      t0.elapsed()
    );
    tokenizer_cache.insert(m, (tk, ids));
  }

  let summary_csv = out_root.join("summary.csv");
  let leaderboard_md = out_root.join("summary.md");

  let mut completed: Vec<(usize, RunConfig, RunResult)> = Vec::new();
  let sweep_started = Instant::now();

  for (i, cfg) in cfgs.iter().enumerate() {
    let run_id = i + 1;
    let (tokenizer, token_ids) = tokenizer_cache
      .get(&cfg.num_merges)
      .expect("tokenizer should be cached");

    println!(
      "\n=== run {run_id:03}/{total}  {label} ===\n  {fp}",
      total = cfgs.len(),
      label = cfg.label,
      fp = cfg.fingerprint(),
    );

    let result = run_one(cfg, tokenizer, token_ids);

    println!(
      "  -> final_eval={:.4}  best_eval={:.4}@{}  wall={:.1}s",
      result.final_eval_loss, result.best_eval_loss, result.best_eval_step, result.wall_clock_secs
    );

    let run_dir = out_root
      .join("runs")
      .join(format!("{run_id:03}_{}", cfg.label));
    if let Err(e) = write_run_files(&run_dir, cfg, &result) {
      eprintln!("  !! failed to write run files: {e}");
    }
    if let Err(e) = append_summary_row(&summary_csv, run_id, cfg, &result) {
      eprintln!("  !! failed to append summary row: {e}");
    }

    completed.push((run_id, cfg.clone(), result));

    // rewrite leaderboard after every run so we have partial results if it
    // crashes / gets killed
    if let Err(e) = rewrite_leaderboard(&leaderboard_md, &completed) {
      eprintln!("  !! failed to rewrite leaderboard: {e}");
    }
  }

  println!(
    "\n=== sweep complete: {} runs in {:.1} min ===",
    completed.len(),
    sweep_started.elapsed().as_secs_f32() / 60.0
  );
  println!("results: {}", out_root.display());
}
