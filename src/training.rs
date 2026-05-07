use crate::gpt::Gpt;
use crate::loss::*;
use crate::optimizer::{Adam, clip_grad_norm};
use crate::tokenizer::Tokenizer;

/// Encode documents independently and splice `eos_id` between adjacent
/// documents.
pub fn encode_documents_with_eos(
  tokenizer: &Tokenizer,
  documents: &[&str],
  eos_id: usize,
) -> Vec<usize> {
  // TODO: encode each document separately and put eos_id between documents.
  // let mut tokenized_docs = Vec::with_capacity(documents.len());
  let tokenized_docs = documents
    .iter()
    .map(|doc| tokenizer.encode(doc))
    .collect::<Vec<_>>();
  let len = tokenized_docs.iter().map(|d| d.len()).sum::<usize>();
  let mut joined = Vec::with_capacity(len + tokenized_docs.len());
  for doc in &tokenized_docs {
    joined.extend_from_slice(doc);
    joined.push(eos_id);
  }
  joined.pop();

  joined
}

/// Split a token sequence into `(inputs, targets)` for next-token prediction.
///
/// Given `[A, B, C, D]`, returns `([A, B, C], [B, C, D])` — each `targets[i]`
/// is the token that should follow `inputs[i]`. This "shift by one" operation
/// turns a raw token stream into training data that `cross_entropy` can score.
///
/// Panics if `tokens.len() < 2` (you need at least two tokens to form one pair).
pub fn make_training_pair(tokens: &[usize]) -> (Vec<usize>, Vec<usize>) {
  assert!(tokens.len() > 1);
  (tokens[..tokens.len() - 1].to_vec(), tokens[1..].to_vec())
}

/// Pull a training window out of a flat token stream.
///
/// Reads `context_len + 1` tokens starting at `offset` and feeds them
/// through `make_training_pair` to get `(inputs, targets)` of length
/// `context_len` each. The `+1` is because next-token prediction needs
/// one extra token at the end to serve as the final target.
///
/// Splitting this out (rather than computing offsets inline in the
/// training loop) gives us a clean unit-test surface: given a known
/// stream and offset, the exact window is predictable.
///
/// Panics if `offset + context_len + 1 > tokens.len()`.
pub fn sample_window(
  tokens: &[usize],
  offset: usize,
  context_len: usize,
) -> (Vec<usize>, Vec<usize>) {
  make_training_pair(&tokens[offset..offset + context_len + 1])
}

/// One full training step. Runs forward, computes cross-entropy loss,
/// runs backward to produce gradients, then applies `sgd_step` to every
/// parameter. Returns the loss computed *before* this step's update —
/// that's the number to track if you're watching the loss curve go down.
pub fn train_step(model: &mut Gpt, inputs: &[usize], targets: &[usize], lr: f32) -> f32 {
  let (logits, cache) = model.forward(inputs);
  let loss = cross_entropy(&logits, targets);
  let d_logits = cross_entropy_backward(&logits, targets);
  let grads = model.backward(inputs, &d_logits, &cache);
  model.sgd_step(&grads, lr);
  loss
}

/// One full Adam training step. Same contract as `train_step` — runs
/// forward, computes cross-entropy loss, runs backward, clips the global
/// gradient L2 norm to `max_grad_norm`, then applies one Adam update.
/// Returns `(loss, unclipped_grad_norm)` — both measured *before* the
/// update lands. Loss is the curve to watch; the unclipped grad norm is
/// what training diagnostics chart (clip saturation = sustained values
/// above the clip threshold).
///
/// The `Adam` holds per-parameter state (`m`, `v`, `t`) and must be
/// constructed once with `Adam::new(&model, lr)` before the loop —
/// reusing the same `Adam` across calls is what makes the running
/// averages accumulate and the step counter increment. Constructing
/// a fresh `Adam` every call would be equivalent to SGD-with-extra-steps.
///
/// Standard transformer training uses `max_grad_norm = 1.0`. Pass
/// `f32::INFINITY` to disable clipping entirely (e.g., for diagnostic
/// runs comparing against an unclipped baseline).
pub fn train_step_adam(
  model: &mut Gpt,
  inputs: &[usize],
  targets: &[usize],
  adam: &mut Adam,
  max_grad_norm: f32,
) -> (f32, f32) {
  let (logits, cache) = model.forward(inputs);
  let loss = cross_entropy(&logits, targets);
  let d_logits = cross_entropy_backward(&logits, targets);
  let mut grads = model.backward(inputs, &d_logits, &cache);
  let grad_norm = clip_grad_norm(&mut grads, max_grad_norm);
  adam.step(model, &grads);
  (loss, grad_norm)
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::gpt::Gpt;
  use crate::loss::cross_entropy;

  #[test]
  fn encode_documents_with_eos_splices_eos_between_documents() {
    let mut tokenizer = Tokenizer::new();
    let eos_id = tokenizer.add_special_token("<|eos|>");

    let ids = encode_documents_with_eos(&tokenizer, &["ab", "cd", "ef"], eos_id);

    assert_eq!(
      ids,
      vec![
        b'a' as usize,
        b'b' as usize,
        eos_id,
        b'c' as usize,
        b'd' as usize,
        eos_id,
        b'e' as usize,
        b'f' as usize,
      ]
    );
  }

  #[test]
  fn encode_documents_with_eos_uses_supplied_eos_id() {
    let mut tokenizer = Tokenizer::new();
    let sep_id = tokenizer.add_special_token("<|document-boundary|>");

    let ids = encode_documents_with_eos(&tokenizer, &["a", "b"], sep_id);

    assert_eq!(ids, vec![b'a' as usize, sep_id, b'b' as usize]);
  }

  #[test]
  fn encode_documents_with_eos_does_not_let_merges_cross_documents() {
    let mut tokenizer = Tokenizer::new();
    tokenizer.train("abababab", 1);
    let eos_id = tokenizer.add_special_token("<|eos|>");

    let ids = encode_documents_with_eos(&tokenizer, &["a", "b"], eos_id);

    assert_eq!(ids, vec![b'a' as usize, eos_id, b'b' as usize]);
  }

  #[test]
  fn untrained_model_has_maximum_entropy_loss() {
    // A fresh Gpt has all weights initialized to zero. With zero weights:
    //   - token embeddings → [0, 0, ..., 0] for every token
    //   - positional embeddings → [0, 0, ..., 0] for every position
    //   - everything downstream propagates zeros
    //   - final logits are all zeros: shape [seq_len, vocab_size]
    // softmax of all-zeros is the uniform distribution [1/V, 1/V, ..., 1/V],
    // so every target has probability 1/V. The cross-entropy loss is:
    //   -ln(1/V) = ln(V)
    // regardless of what the targets actually are. This is the "random guessing"
    // baseline — any trained model should do better than this.
    //
    // vocab=8, context=16, d_model=4, 1 head, d_ff=8, 2 layers
    let vocab_size = 8;
    let model = Gpt::new(vocab_size, 16, 4, 1, 8, 2);

    // Tiny fake token stream. Values don't matter — loss is ln(vocab_size)
    // no matter what, as long as they're in [0, vocab_size).
    let tokens = [3, 1, 4, 1, 5, 2];
    let (inputs, targets) = make_training_pair(&tokens);

    let (logits, cache) = model.forward(&inputs);
    let loss = cross_entropy(&logits, &targets);

    let expected = (vocab_size as f32).ln();
    assert!(
      (loss - expected).abs() < 1e-5,
      "expected ~{expected}, got {loss}"
    );
  }

  use crate::tensor::Tensor;

  /// The payoff test: if forward, loss, backward, and sgd_step are all
  /// wired correctly, then running `train_step` repeatedly on a single
  /// fixed (inputs, targets) pair must *strictly decrease* the loss every
  /// step — the model is just memorizing one input.
  ///
  /// This is the canonical "overfit a single batch" integration check.
  /// If any piece of the pipeline has a sign flip, a transposed tensor,
  /// or a missed parameter update, the loss either plateaus or oscillates
  /// and one of the per-step assertions below catches it.
  ///
  /// A freshly-constructed `Gpt` has all-zero embeddings and all-zero
  /// `output_proj`, which puts the model at a degenerate fixed point:
  /// logits are zero, gradients end up zero, and nothing moves. We break
  /// that symmetry below with small non-zero embedding rows and a
  /// non-zero output projection. Attention / FFN weights stay at zero
  /// (their residual connections make zero-init behave as identity).
  #[test]
  fn loss_decreases_over_repeated_train_steps() {
    let vocab_size = 4;
    let d_model = 4;
    let max_seq = 8;
    let mut model = Gpt::new(vocab_size, max_seq, d_model, 1, 8, 1);

    // Deterministic small non-zero init to escape the all-zero fixed point.
    let init = |i: usize| -> f32 { ((i as f32 + 1.0) * 1.7).sin() * 0.2 };
    for t in 0..vocab_size {
      let row: Vec<f32> = (0..d_model).map(|i| init(t * d_model + i)).collect();
      model.token_emb.set_weight(t, &row);
    }
    for p in 0..max_seq {
      let row: Vec<f32> = (0..d_model).map(|i| init(100 + p * d_model + i)).collect();
      model.pos_emb.set_weight(p, &row);
    }
    let op: Vec<f32> = (0..d_model * vocab_size).map(|i| init(200 + i)).collect();
    model.output_proj = Tensor::new(op, vec![d_model, vocab_size]);

    let tokens = [3, 1, 2, 0, 3];
    let (inputs, targets) = make_training_pair(&tokens);

    let lr = 0.1;
    let mut prev = train_step(&mut model, &inputs, &targets, lr);
    for step in 1..10 {
      let cur = train_step(&mut model, &inputs, &targets, lr);
      assert!(
        cur < prev,
        "step {step}: loss did not decrease ({prev} → {cur})"
      );
      prev = cur;
    }
  }

  /// Given a known token stream, a fixed offset, and a fixed
  /// context length, `sample_window` must:
  ///   - Read exactly `context_len + 1` tokens starting at `offset`
  ///   - Return `(inputs, targets)` shifted by one within that window
  /// So for tokens `[10, 20, 30, 40, 50, 60]`, offset 1, context 3:
  ///   window  = [20, 30, 40, 50]   (4 tokens = context_len + 1)
  ///   inputs  = [20, 30, 40]
  ///   targets = [30, 40, 50]
  #[test]
  fn sample_window_extracts_correct_slice_at_offset() {
    let tokens = [10, 20, 30, 40, 50, 60];
    let (inputs, targets) = sample_window(&tokens, 1, 3);
    assert_eq!(inputs, vec![20, 30, 40]);
    assert_eq!(targets, vec![30, 40, 50]);

    // Also check offset 0 (start of stream).
    let (inputs, targets) = sample_window(&tokens, 0, 2);
    assert_eq!(inputs, vec![10, 20]);
    assert_eq!(targets, vec![20, 30]);

    // Also check the right edge: last legal offset for context_len=3
    // on a 6-token stream is 6 - 3 - 1 = 2.
    let (inputs, targets) = sample_window(&tokens, 2, 3);
    assert_eq!(inputs, vec![30, 40, 50]);
    assert_eq!(targets, vec![40, 50, 60]);
  }

  /// Full-pipeline integration test for stage 12: random weight init
  /// (`randomize_weights`) → repeated windowed sampling
  /// (`next_range` + `sample_window`) → `train_step` in a loop. If
  /// every piece works, training a freshly-randomized model on a
  /// short repeating synthetic token stream must drop the loss
  /// substantially within ~100 steps. The stream is short and
  /// repeats, so the model can essentially memorize it.
  ///
  /// Failure modes this catches:
  ///   - `randomize_weights` producing init that's too large/small
  ///     (training stalls or explodes)
  ///   - `sample_window` returning the wrong slice shape
  ///   - `next_range` clipping the high end (offset 0 gets stuck)
  ///   - any drift in the train_step ↔ backward ↔ sgd pipeline
  #[test]
  fn random_init_plus_windowed_sampling_reduces_loss() {
    use crate::rng::Rng;

    let vocab = 8;
    let context_len = 4;
    let mut model = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    let mut rng = Rng::new(42);
    model.randomize_weights(&mut rng);

    // Repeating synthetic stream — easy memorization target.
    let tokens: Vec<usize> = (0..vocab).cycle().take(40).collect();

    // Baseline loss on a fixed window before any training.
    let (probe_inputs, probe_targets) = sample_window(&tokens, 0, context_len);
    let initial_loss = cross_entropy(&model.forward(&probe_inputs).0, &probe_targets);

    // Train for N steps, drawing a fresh random window each step.
    let lr = 0.05;
    let num_steps = 200;
    let max_offset = tokens.len() - context_len; // last legal offset (exclusive)
    for _ in 0..num_steps {
      let offset = rng.next_range(0, max_offset);
      let (inputs, targets) = sample_window(&tokens, offset, context_len);
      train_step(&mut model, &inputs, &targets, lr);
    }

    // Final loss on the same probe window.
    let final_loss = cross_entropy(&model.forward(&probe_inputs).0, &probe_targets);

    assert!(
      final_loss < initial_loss * 0.5,
      "expected substantial loss reduction, got {initial_loss} -> {final_loss}"
    );
  }

  /// Adam analog of `random_init_plus_windowed_sampling_reduces_loss`.
  /// Exercises the full real-training pipeline — random init, windowed
  /// sampling from a short repeating token stream, repeated Adam steps
  /// — and asserts that loss drops substantially within a modest
  /// budget of steps.
  ///
  /// This is the "Adam works in the real training loop" check. The SGD
  /// version of this test needed `lr = 0.05` and 200 steps to cut loss
  /// in half; Adam should do at least as well, usually better, with
  /// its standard `lr = 1e-3`. Using the same step budget (200) and
  /// bound (< initial/2) keeps the comparison honest.
  ///
  /// Failure modes this catches:
  ///   - `train_step_adam` forgetting to call `adam.step` (loss stays
  ///     flat at the random-init level).
  ///   - Constructing a fresh `Adam` inside the step function instead
  ///     of reusing the passed-in one (running averages reset every
  ///     call, bias correction is always t=1, learning stalls).
  ///   - Calling the wrong thing on the model (e.g., `model.sgd_step`
  ///     instead of `adam.step`).
  #[test]
  fn adam_plus_windowed_sampling_reduces_loss() {
    use crate::optimizer::Adam;
    use crate::rng::Rng;

    let vocab = 8;
    let context_len = 4;
    let mut model = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    let mut rng = Rng::new(42);
    model.randomize_weights(&mut rng);

    let tokens: Vec<usize> = (0..vocab).cycle().take(40).collect();

    let (probe_inputs, probe_targets) = sample_window(&tokens, 0, context_len);
    let initial_loss = cross_entropy(&model.forward(&probe_inputs).0, &probe_targets);

    let lr = 1e-3;
    let mut adam = Adam::new(&model, lr);
    let num_steps = 200;
    let max_offset = tokens.len() - context_len;
    for _ in 0..num_steps {
      let offset = rng.next_range(0, max_offset);
      let (inputs, targets) = sample_window(&tokens, offset, context_len);
      let _ = train_step_adam(&mut model, &inputs, &targets, &mut adam, 1.0);
    }

    let final_loss = cross_entropy(&model.forward(&probe_inputs).0, &probe_targets);
    assert!(
      final_loss < initial_loss * 0.5,
      "expected substantial loss reduction, got {initial_loss} -> {final_loss}"
    );
  }

  #[test]
  fn make_training_pair_shifts_by_one() {
    // [10, 20, 30, 40] →
    //   inputs  = [10, 20, 30]  (everything except the last)
    //   targets = [20, 30, 40]  (everything except the first)
    // Position i of inputs should predict targets[i]:
    //   see 10 → predict 20
    //   see 10, 20 → predict 30
    //   see 10, 20, 30 → predict 40
    let tokens = [10, 20, 30, 40];
    let (inputs, targets) = make_training_pair(&tokens);
    assert_eq!(inputs, vec![10, 20, 30]);
    assert_eq!(targets, vec![20, 30, 40]);
  }
}
