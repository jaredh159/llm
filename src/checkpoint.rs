//! Save/load full training state to a single binary file so a long
//! training run can be paused and resumed cleanly.
//!
//! What "full training state" means is the bookkeeping question this
//! stage hinges on. The point of resumption is that loss continues
//! along the same trajectory it would have followed without the pause —
//! "bit-for-bit" if everything is correctly serialized. To get that:
//!
//!   - Model weights — every parameter `Tensor` in `Gpt`. Obvious.
//!   - Optimizer state — `Adam`'s `m`, `v`, and `t`. Forgetting these
//!     means resume re-warms the moment buffers from zero, which spikes
//!     the effective learning rate for the first ~100 steps.
//!   - Step count — drives the LR schedule. Forgetting it means resume
//!     restarts warmup from zero.
//!   - Tokenizer — vocab + merges. Strictly speaking the tokenizer is
//!     fixed across a run, but checkpointing it makes a checkpoint file
//!     self-contained: you can hand someone one file and they can
//!     decode + continue training.
//!
//! Backed by `serde` + `bincode` for the actual on-disk format. f32s
//! round-trip bit-exactly through bincode, which is what makes the
//! "resume == continuous training" integration test possible.

use std::path::Path;

use crate::{gpt::Gpt, optimizer::Adam, tokenizer::Tokenizer};

/// A complete snapshot of a training run at one moment in time. Hand
/// this to `save` to write it to disk; `load` reconstructs an
/// equivalent `Checkpoint` from a file written that way.
///
/// Keep the field set minimal but complete: every piece of state the
/// training loop *reads* between steps must round-trip through here,
/// or resume will silently diverge from the un-paused run.
///
/// `run_dir` carries the relative path to the JSONL events log that
/// belongs to this training run. Persisted so that resumes append to
/// the same `events.jsonl` instead of starting a fresh run dir on
/// every `cargo run`. `None` means "no logger context yet" — the resume
/// path treats that as "open a new run dir".
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Checkpoint {
  pub model: Gpt,
  pub adam: Adam,
  pub tokenizer: Tokenizer,
  pub run_dir: Option<String>,
}

/// Convenience alias for the two error sources `save` / `load` both
/// touch — `std::io::Error` from filesystem ops, `bincode::Error` from
/// (de)serialization. A `Box<dyn Error>` lets `?` propagate either one
/// without forcing a custom error enum on a learning-project codebase.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Serialize a `Checkpoint` to `path` in binary form.
///
/// Truncates `path` if it already exists. The on-disk layout is whatever
/// `bincode` produces from the `Checkpoint` struct's `Serialize` impl —
/// no manual byte order, no manual length prefixes, no schema versioning.
/// (Versioning is something to add the day we change the `Checkpoint`
/// struct in a backwards-incompatible way.)
pub fn save(path: &Path, checkpoint: &Checkpoint) -> Result<()> {
  let file = std::fs::File::create(path)?;
  let mut writer = std::io::BufWriter::new(file);
  Ok(bincode::serialize_into(&mut writer, checkpoint)?)
}

/// Deserialize a `Checkpoint` from a file written by `save`.
///
/// Errors propagate either from the filesystem (file missing, permission
/// denied) or from bincode (file corrupted or schema mismatch).
pub fn load(path: &Path) -> Result<Checkpoint> {
  let file = std::fs::File::open(path)?;
  let mut reader = std::io::BufReader::new(file);
  Ok(bincode::deserialize_from(&mut reader)?)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::optimizer::Adam;
  use crate::tensor::Tensor;

  /// Round-trip sanity: build a Checkpoint with non-zero state planted
  /// across the model, optimizer, and tokenizer, save it to disk, load
  /// it back, and verify each piece survived bit-exactly.
  ///
  /// We can't just `bincode::serialize` both checkpoints and compare
  /// bytes — `Tokenizer.index` is a `HashMap`, and bincode serializes
  /// HashMaps in iteration order, which is randomized per process.
  /// Two consecutive serializations of the *same* HashMap produce
  /// different byte sequences, so a byte-equality round-trip would be
  /// flaky in a maddening way. Compare specific fields instead.
  ///
  /// Failure modes this catches:
  ///   - Forgot to derive `Serialize`/`Deserialize` somewhere in the
  ///     tree (won't compile — the strictest possible check).
  ///   - One of `Adam`'s fields silently elided (e.g. you serialize
  ///     `m` and `v` but skip `t` — `loaded.adam.t` is now 0 and the
  ///     bias correction on the next step blows up).
  ///   - f32 round-trip is lossy somehow (paranoia — bincode handles
  ///     f32 bit-exactly, but if anyone ever swaps the format for JSON
  ///     this test starts failing for the right reason).
  #[test]
  fn checkpoint_round_trips_through_save_and_load() {
    let mut model = Gpt::new(4, 8, 4, 1, 8, 1);
    // Plant a recognizable pattern in a couple of tensors so the
    // round-trip has something non-zero to verify.
    model.token_emb.set_weight(0, &[0.1, 0.2, 0.3, 0.4]);
    model.output_proj = Tensor::new((0..16).map(|i| i as f32 * 0.1 - 0.5).collect(), vec![4, 4]);

    // Adam state needs to round-trip too: t (step counter), lr, and
    // the moment buffers. Plant non-defaults across all three.
    let mut adam = Adam::new(&model, 1e-3);
    adam.t = 42;
    adam.lr = 7e-4;
    adam.m.d_token_emb_weight.data[0] = 0.5;
    adam.v.d_output_proj.data[0] = 0.25;

    let tokenizer = Tokenizer::new();
    let original = Checkpoint { model, adam, tokenizer, run_dir: None };

    let path = std::env::temp_dir().join("llm_checkpoint_roundtrip.bin");
    save(&path, &original).expect("save");
    let loaded = load(&path).expect("load");

    // Model weights survive bit-exactly.
    assert_eq!(
      loaded.model.token_emb.weight.data,
      original.model.token_emb.weight.data,
    );
    assert_eq!(
      loaded.model.output_proj.data,
      original.model.output_proj.data,
    );
    assert_eq!(
      loaded.model.output_proj.shape,
      original.model.output_proj.shape,
    );

    // Adam scalar fields and moment buffers survive bit-exactly.
    assert_eq!(loaded.adam.t, original.adam.t);
    assert_eq!(loaded.adam.lr, original.adam.lr);
    assert_eq!(
      loaded.adam.m.d_token_emb_weight.data,
      original.adam.m.d_token_emb_weight.data,
    );
    assert_eq!(
      loaded.adam.v.d_output_proj.data,
      original.adam.v.d_output_proj.data,
    );

    // Tokenizer's order-preserving fields (vocab is a Vec, not a
    // HashMap) survive. We deliberately don't assert anything about
    // `index` — re-deriving it from `vocab` would be the right move
    // if the equality of `index` ever mattered downstream.
    assert_eq!(loaded.tokenizer.vocab, original.tokenizer.vocab);
  }

  #[test]
  fn checkpoint_round_trips_tokenizer_special_tokens() {
    let model = Gpt::new(4, 8, 4, 1, 8, 1);
    let adam = Adam::new(&model, 1e-3);
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("ab ab", 1);
    let eos_id = tokenizer.add_special_token("<|eos|>");

    let original = Checkpoint { model, adam, tokenizer, run_dir: None };

    let path = std::env::temp_dir().join("llm_checkpoint_special_tokens.bin");
    save(&path, &original).expect("save");
    let loaded = load(&path).expect("load");

    assert_eq!(loaded.tokenizer.special_token_id("<|eos|>"), Some(eos_id));
    assert_eq!(loaded.tokenizer.vocab_size(), 258);
  }

  /// The integration test that justifies this whole stage: resuming
  /// from a checkpoint must produce *bit-for-bit identical* weights
  /// and optimizer state to what continuous (un-paused) training would
  /// have produced. No amount of unit-test scaffolding can prove this
  /// without actually taking the round-trip and continuing training
  /// from the loaded state.
  ///
  /// Setup: two parallel runs starting from the same deterministic init.
  ///   - Run A: 6 continuous training steps.
  ///   - Run B: 3 steps, save, load, 3 more steps.
  ///
  /// At the end, A and B must serialize to identical byte sequences.
  /// Byte comparison is a *complete* equality check here because `Gpt`
  /// and `Adam` contain only `Vec`s and primitives — no HashMap, no
  /// other order-dependent containers.
  ///
  /// Failure modes this catches that the round-trip test alone misses:
  ///   - Forgot to save `Adam.t` — bias correction blows up on the
  ///     first post-load step, weights diverge from A immediately.
  ///   - Forgot to save `Adam.m` or `Adam.v` — moment buffers reset
  ///     to zero, effective LR jumps, weights diverge gradually.
  ///   - Forgot to save some block-internal parameter — that block
  ///     resumes from zero-init, loss spikes, weights diverge.
  ///
  /// Pass `max_grad_norm = f32::INFINITY` to disable any future-wired
  /// gradient clipping — both runs need the *same* (no-clip) behavior
  /// for the comparison to be meaningful.
  #[test]
  fn resume_after_checkpoint_matches_continuous_training_bit_for_bit() {
    use crate::training::{make_training_pair, train_step_adam};

    // Deterministic non-zero init — breaks the all-zero fixed point so
    // gradients flow and weights actually move during training.
    let make_seeded_model = || {
      let mut model = Gpt::new(4, 8, 4, 1, 8, 1);
      let init = |i: usize| -> f32 { ((i as f32 + 1.0) * 1.7).sin() * 0.2 };
      for t in 0..4 {
        let row: Vec<f32> = (0..4).map(|i| init(t * 4 + i)).collect();
        model.token_emb.set_weight(t, &row);
      }
      for p in 0..8 {
        let row: Vec<f32> = (0..4).map(|i| init(100 + p * 4 + i)).collect();
        model.pos_emb.set_weight(p, &row);
      }
      let op: Vec<f32> = (0..16).map(|i| init(200 + i)).collect();
      model.output_proj = Tensor::new(op, vec![4, 4]);
      model
    };

    let tokens = [3, 1, 2, 0, 3];
    let (inputs, targets) = make_training_pair(&tokens);

    // Run A: 6 continuous training steps.
    let mut model_a = make_seeded_model();
    let mut adam_a = Adam::new(&model_a, 1e-3);
    for _ in 0..6 {
      let _ = train_step_adam(&mut model_a, &inputs, &targets, &mut adam_a, f32::INFINITY);
    }

    // Run B: 3 steps, save, load, 3 more steps.
    let mut model_b = make_seeded_model();
    let mut adam_b = Adam::new(&model_b, 1e-3);
    for _ in 0..3 {
      let _ = train_step_adam(&mut model_b, &inputs, &targets, &mut adam_b, f32::INFINITY);
    }
    let path = std::env::temp_dir().join("llm_checkpoint_resume.bin");
    let checkpoint = Checkpoint {
      model: model_b,
      adam: adam_b,
      tokenizer: Tokenizer::new(),
      run_dir: None,
    };
    save(&path, &checkpoint).expect("save");
    let loaded = load(&path).expect("load");
    let mut model_b = loaded.model;
    let mut adam_b = loaded.adam;
    for _ in 0..3 {
      let _ = train_step_adam(&mut model_b, &inputs, &targets, &mut adam_b, f32::INFINITY);
    }

    // The whole-stage claim: A and B are bit-identical. Serialize each
    // (model, adam) pair to bincode bytes and compare directly — both
    // structs are HashMap-free so the byte layout is deterministic.
    let bytes_a = bincode::serialize(&(&model_a, &adam_a)).expect("serialize a");
    let bytes_b = bincode::serialize(&(&model_b, &adam_b)).expect("serialize b");
    assert_eq!(
      bytes_a, bytes_b,
      "post-resume state diverged from continuous training"
    );
  }
}
