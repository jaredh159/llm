// Stage 15: Performance benchmark harness.
//
// Fixed-work bench binary for timing the train-step loop without
// the overhead (tokenizer training, corpus I/O, observability) that
// dominates startup in `bin/train.rs`.
//
// Skips tokenization entirely — generates a fake token stream of
// random ids in [0, VOCAB). We don't care about loss here; only
// per-phase wall time.
//
// Usage:
//     cargo build --release --bin bench
//     ./target/release/bench
//     hyperfine --warmup 2 --min-runs 5 ./target/release/bench

use std::time::{Duration, Instant};

use llm::gpt::{Gpt, GptCache, GptGrads};
use llm::loss::{cross_entropy, cross_entropy_backward};
use llm::optimizer::Adam;
use llm::rng::Rng;
use llm::tensor::Tensor;
use llm::training::sample_window;

// Keep these identical to `bin/train.rs` defaults so bench numbers
// reflect real training perf on the model shape we actually train.
const VOCAB_SIZE: usize = 4352; // 256 base + 4096 merges
const CONTEXT_LEN: usize = 64;
const MAX_SEQ_LEN: usize = 64;
const D_MODEL: usize = 64;
const NUM_HEADS: usize = 4;
const D_FF: usize = 256;
const NUM_LAYERS: usize = 4;

const SEED: u64 = 42;
const NUM_STEPS: usize = 100;
const FAKE_CORPUS_TOKENS: usize = 4096;

fn main() {
  let mut rng = Rng::new(SEED);

  // Fake token stream. VOCAB_SIZE affects softmax/embedding cost, so
  // we want it realistic, but the token *values* don't matter for
  // wall-time measurement.
  let tokens: Vec<usize> = (0..FAKE_CORPUS_TOKENS)
    .map(|_| rng.next_range(0, VOCAB_SIZE))
    .collect();

  let mut model = Gpt::new(
    VOCAB_SIZE,
    MAX_SEQ_LEN,
    D_MODEL,
    NUM_HEADS,
    D_FF,
    NUM_LAYERS,
  );
  model.randomize_weights(&mut rng);
  let mut adam = Adam::new(&model, 1e-3);

  // One untimed warmup step so first-touch allocations and cold caches
  // don't skew the first measured iteration.
  {
    let offset = rng.next_range(0, tokens.len() - CONTEXT_LEN - 1);
    let (inputs, targets) = sample_window(&tokens, offset, CONTEXT_LEN);
    let (logits, cache) = model.forward(&inputs);
    let d_logits = cross_entropy_backward(&logits, &targets);
    let grads = model.backward(&inputs, &d_logits, &cache);
    adam.step(&mut model, &grads);
  }

  let mut fwd = Vec::with_capacity(NUM_STEPS);
  let mut bwd = Vec::with_capacity(NUM_STEPS);
  let mut opt = Vec::with_capacity(NUM_STEPS);

  // Per-phase backward timing. After stage 16, Phase 0 ("recompute fwd")
  // is eliminated — backward reads activations from the cache built during
  // forward instead of re-running the whole forward pass. The legacy version
  // is still measured below for direct A/B comparison.
  let mut bwd_phases_cached: [Duration; 4] = [Duration::ZERO; 4];
  let mut bwd_phases_legacy: [Duration; 5] = [Duration::ZERO; 5];
  let mut bwd_legacy = Vec::with_capacity(NUM_STEPS);

  let total_start = Instant::now();
  for _ in 0..NUM_STEPS {
    let offset = rng.next_range(0, tokens.len() - CONTEXT_LEN - 1);
    let (inputs, targets) = sample_window(&tokens, offset, CONTEXT_LEN);

    let t0 = Instant::now();
    let (logits, cache) = model.forward(&inputs);
    let _loss = cross_entropy(&logits, &targets);
    fwd.push(t0.elapsed());

    let t1 = Instant::now();
    let d_logits = cross_entropy_backward(&logits, &targets);
    let grads =
      backward_with_phase_timings_cached(&model, &inputs, &d_logits, &cache, &mut bwd_phases_cached);
    bwd.push(t1.elapsed());

    // A/B: also measure the legacy recompute-everything backward on the
    // same step. Result is discarded; we only care about the wall time.
    let t1b = Instant::now();
    let _ = backward_with_phase_timings_legacy(&model, &inputs, &d_logits, &mut bwd_phases_legacy);
    bwd_legacy.push(t1b.elapsed());

    let t2 = Instant::now();
    adam.step(&mut model, &grads);
    opt.push(t2.elapsed());
  }
  let total = total_start.elapsed();

  println!("=== bench (N={NUM_STEPS} steps) ===");
  println!(
    "model: d_model={D_MODEL} heads={NUM_HEADS} layers={NUM_LAYERS} ctx={CONTEXT_LEN} vocab={VOCAB_SIZE}"
  );
  println!();
  print_stats("forward         ", &fwd);
  print_stats("backward (cache)", &bwd);
  print_stats("backward (legcy)", &bwd_legacy);
  print_stats("opt step        ", &opt);
  println!();

  println!("--- backward (CACHED, stage 16) breakdown (mean ms/step) ---");
  let bwd_cached_mean: f64 =
    bwd.iter().map(|d| d.as_secs_f64() * 1000.0).sum::<f64>() / NUM_STEPS as f64;
  for (name, dur) in BWD_PHASE_NAMES_CACHED.iter().zip(bwd_phases_cached.iter()) {
    let ms = dur.as_secs_f64() * 1000.0 / NUM_STEPS as f64;
    let pct = 100.0 * ms / bwd_cached_mean;
    println!("  {name:<18} {ms:>7.3}ms  ({pct:>5.1}% of backward)");
  }

  println!();
  println!("--- backward (LEGACY, recompute) breakdown (mean ms/step) ---");
  let bwd_legacy_mean: f64 =
    bwd_legacy.iter().map(|d| d.as_secs_f64() * 1000.0).sum::<f64>() / NUM_STEPS as f64;
  for (name, dur) in BWD_PHASE_NAMES_LEGACY.iter().zip(bwd_phases_legacy.iter()) {
    let ms = dur.as_secs_f64() * 1000.0 / NUM_STEPS as f64;
    let pct = 100.0 * ms / bwd_legacy_mean;
    println!("  {name:<18} {ms:>7.3}ms  ({pct:>5.1}% of backward)");
  }

  println!();
  let speedup = bwd_legacy_mean / bwd_cached_mean;
  let saved_ms = bwd_legacy_mean - bwd_cached_mean;
  println!(
    "stage 16 win:  backward {bwd_legacy_mean:.3}ms → {bwd_cached_mean:.3}ms  ({speedup:.2}× speedup, saved {saved_ms:.3}ms/step)"
  );

  println!();
  println!(
    "total:    {:>7.3}ms/step  ({:.2}s for {NUM_STEPS} steps)",
    total.as_secs_f64() * 1000.0 / NUM_STEPS as f64,
    total.as_secs_f64(),
  );
}

const BWD_PHASE_NAMES_CACHED: [&str; 4] = [
  "1_output_proj_bwd",
  "2_final_norm_bwd",
  "3_blocks_bwd",
  "4_embedding_bwd",
];

const BWD_PHASE_NAMES_LEGACY: [&str; 5] = [
  "0_recompute_fwd",
  "1_output_proj_bwd",
  "2_final_norm_bwd",
  "3_blocks_bwd",
  "4_embedding_bwd",
];

/// Stage 16 version. Mirror of `Gpt::backward` with per-phase timers,
/// reading every intermediate from the supplied `GptCache` instead of
/// re-running the forward pass. Phase 0 (recompute) is eliminated by
/// design — that's the whole point of activation caching.
fn backward_with_phase_timings_cached(
  model: &Gpt,
  token_ids: &[usize],
  d_logits: &Tensor,
  cache: &GptCache,
  phase_times: &mut [Duration; 4],
) -> GptGrads {
  // Phase 1: output projection matmul_backward.
  let t = Instant::now();
  let (d_normalized, d_output_proj) =
    Tensor::matmul_backward(&cache.normalized, &model.output_proj, d_logits);
  phase_times[0] += t.elapsed();

  // Phase 2: final_norm.backward.
  let t = Instant::now();
  let (mut d_x, d_final_norm_gamma, d_final_norm_beta) = model
    .final_norm
    .backward(&d_normalized, &cache.final_norm_cache);
  phase_times[1] += t.elapsed();

  // Phase 3: transformer block backward, reversed.
  let t = Instant::now();
  let mut block_grads = Vec::with_capacity(model.blocks.len());
  for (i, block) in model.blocks.iter().enumerate().rev() {
    let block_grad = block.backward(&d_x, &cache.block_caches[i]);
    d_x = block_grad.d_input.clone();
    block_grads.push(block_grad);
  }
  block_grads.reverse();
  phase_times[2] += t.elapsed();

  // Phase 4: embedding-sum split + both embedding table backwards.
  let t = Instant::now();
  let (d_tok_out, d_pos_out) = Tensor::add_backward(&d_x);
  let positions: Vec<usize> = (0..token_ids.len()).collect();
  let d_token_emb_weight = model
    .token_emb
    .backward(token_ids, &d_tok_out, &cache.tok_emb_cache);
  let d_pos_emb_weight = model
    .pos_emb
    .backward(&positions, &d_pos_out, &cache.pos_emb_cache);
  phase_times[3] += t.elapsed();

  GptGrads {
    d_output_proj,
    d_final_norm_gamma,
    d_final_norm_beta,
    d_token_emb_weight,
    d_pos_emb_weight,
    block_grads,
  }
}

/// Pre-stage-16 version. Builds every cache locally by re-running the
/// whole forward pass at the top (Phase 0). Kept around purely for A/B
/// comparison against `_cached` — it is NOT what training uses.
fn backward_with_phase_timings_legacy(
  model: &Gpt,
  token_ids: &[usize],
  d_logits: &Tensor,
  phase_times: &mut [Duration; 5],
) -> GptGrads {
  let seq_len = token_ids.len();

  // Phase 0: recompute forward intermediates (backward needs them).
  let t = Instant::now();
  let (token_embeddings, token_emb_cache) = model.token_emb.forward(token_ids);
  let positions: Vec<usize> = (0..seq_len).collect();
  let (positional_embeddings, pos_emb_cache) = model.pos_emb.forward(&positions);
  let mut x = token_embeddings.add(&positional_embeddings);
  let mut block_inputs = Vec::with_capacity(model.blocks.len());
  for block in &model.blocks {
    block_inputs.push(x.clone());
    let (out, _) = block.forward(&x);
    x = out;
  }
  let (normalized, final_norm_cache) = model.final_norm.forward(&x);
  phase_times[0] += t.elapsed();

  // Phase 1: output projection matmul_backward.
  let t = Instant::now();
  let (d_normalized, d_output_proj) =
    Tensor::matmul_backward(&normalized, &model.output_proj, d_logits);
  phase_times[1] += t.elapsed();

  // Phase 2: final_norm.backward.
  let t = Instant::now();
  let (mut d_x, d_final_norm_gamma, d_final_norm_beta) =
    model.final_norm.backward(&d_normalized, &final_norm_cache);
  phase_times[2] += t.elapsed();

  // Phase 3: transformer block backward, reversed.
  let t = Instant::now();
  let mut block_grads = Vec::with_capacity(model.blocks.len());
  for (i, block) in model.blocks.iter().enumerate().rev() {
    let (_, block_cache) = block.forward(&block_inputs[i]);
    let block_grad = block.backward(&d_x, &block_cache);
    d_x = block_grad.d_input.clone();
    block_grads.push(block_grad);
  }
  block_grads.reverse();
  phase_times[3] += t.elapsed();

  // Phase 4: embedding-sum split + both embedding table backwards.
  let t = Instant::now();
  let (d_tok_out, d_pos_out) = Tensor::add_backward(&d_x);
  let d_token_emb_weight = model
    .token_emb
    .backward(token_ids, &d_tok_out, &token_emb_cache);
  let d_pos_emb_weight = model
    .pos_emb
    .backward(&positions, &d_pos_out, &pos_emb_cache);
  phase_times[4] += t.elapsed();

  GptGrads {
    d_output_proj,
    d_final_norm_gamma,
    d_final_norm_beta,
    d_token_emb_weight,
    d_pos_emb_weight,
    block_grads,
  }
}

fn print_stats(name: &str, xs: &[Duration]) {
  let mut v: Vec<f64> = xs.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
  v.sort_by(|a, b| a.partial_cmp(b).unwrap());
  let median = v[v.len() / 2];
  let mean = v.iter().sum::<f64>() / v.len() as f64;
  let min = v[0];
  let max = v[v.len() - 1];
  println!("{name}: {median:>7.3}ms median  {mean:>7.3}ms mean  [{min:>6.3}, {max:>6.3}]");
}
