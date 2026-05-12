use crate::gpt::{Gpt, GptGrads};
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

/// Same contract as [`train_step_adam`] but processes `batch.len()` windows
/// before stepping the optimizer **once**. Each window contributes a
/// forward + backward pass; per-window gradients are accumulated and
/// **averaged** before clipping + Adam.step. Reported loss is the mean
/// cross-entropy across windows; reported grad norm is the unclipped
/// global L2 norm of the *averaged* gradient (the same number
/// `train_step_adam` reports, just measured on the mean grad).
///
/// `batch` must be non-empty.
///
/// ## Accumulator
///
/// `accumulator` is a caller-owned scratch buffer used to sum per-window
/// gradients. The function zeroes it in place at entry, so its prior
/// contents are irrelevant — but its *shape* must match `model`'s
/// parameter shapes (allocate it once with `GptGrads::zeros_for_adam(&model)`
/// before the training loop and pass it in every step). Hoisting it out
/// of this function eliminates ~68MB of `Tensor::zeros` allocation per
/// step in production-sized models.
///
/// ## Why this exists
///
/// With `batch=1`, every individual window's idiosyncratic gradient
/// pushes the weights directly. Big-batch training (GPT-2 used 512)
/// suppresses that noise by averaging — the part of the gradient that
/// survives the average is the part that's consistent across windows,
/// which is the part that's actually about generalizable structure.
/// Equivalently, the per-token effective learning rate becomes
/// `lr / batch.len()`, so doubling the batch lets you double the lr
/// without the optimizer running away.
///
/// Sequences are processed **serially**, not in parallel — same memory
/// as one window, but the optimizer only steps once per `batch.len()`
/// forward-backward passes.
///
/// ## Equivalence
///
/// With `batch.len() == 1` this is *exactly* equivalent to calling
/// `train_step_adam(model, &batch[0].0, &batch[0].1, adam, max_grad_norm)`:
/// same returned loss, same returned grad norm, same post-step
/// parameters. The matching test pins this down.
pub fn train_step_adam_batched(
  model: &mut Gpt,
  batch: &[(Vec<usize>, Vec<usize>)],
  accumulator: &mut GptGrads,
  adam: &mut Adam,
  max_grad_norm: f32,
) -> (f32, f32) {
  accumulator.zero_in_place();
  let mut loss_sum = 0.0;
  for (inputs, targets) in batch {
    let (logits, cache) = model.forward(inputs);
    loss_sum += cross_entropy(&logits, targets);
    let d_logits = cross_entropy_backward(&logits, targets);
    let grads = model.backward(inputs, &d_logits, &cache);
    accumulator.add_assign(&grads);
  }
  accumulator.scale_in_place(1.0 / batch.len() as f32);
  let grad_norm = clip_grad_norm(accumulator, max_grad_norm);
  adam.step(model, accumulator);
  let loss = loss_sum / batch.len() as f32;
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

  /// `train_step_adam_batched` with a single-element batch must match
  /// `train_step_adam` exactly: same returned loss, same returned grad
  /// norm, same post-step parameters. The math degenerates — "average
  /// of one thing" equals "that thing" — so this is the tightest sanity
  /// check that the scaffolding (forward → loss → backward → clip →
  /// adam.step) is wired up right, before testing the multi-window
  /// averaging behavior in a follow-up test.
  ///
  /// Both models start from the same seed → identical initial weights.
  /// Both Adams start fresh from those models → identical (zero) state.
  /// One Adam step on the same window from the same state must land in
  /// the same place.
  ///
  /// Failure modes this catches:
  ///   - Forgetting to divide accumulated grads by `batch.len()`
  ///     (with batch=1, dividing by 1 is a no-op, so this only catches
  ///     it if you skipped the accumulator entirely).
  ///   - Returning summed loss instead of mean loss (with batch=1,
  ///     same number — but if you wired it as `total_loss` rather than
  ///     `total_loss / batch.len()`, the multi-window test will fail).
  ///   - Calling `clip_grad_norm` on per-window grads before averaging,
  ///     instead of on the averaged grads.
  ///   - Stepping Adam more than once.
  #[test]
  fn train_step_adam_batched_with_one_window_matches_train_step_adam() {
    use crate::optimizer::Adam;
    use crate::rng::Rng;

    let vocab = 8;
    let context_len = 4;

    let mut model_a = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    let mut model_b = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    model_a.randomize_weights(&mut Rng::new(42));
    model_b.randomize_weights(&mut Rng::new(42));

    let mut adam_a = Adam::new(&model_a, 1e-3);
    let mut adam_b = Adam::new(&model_b, 1e-3);

    let tokens: Vec<usize> = (0..vocab).cycle().take(20).collect();
    let (inputs, targets) = sample_window(&tokens, 0, context_len);

    let (loss_a, gn_a) = train_step_adam(&mut model_a, &inputs, &targets, &mut adam_a, 1.0);
    let mut acc_b = GptGrads::zeros_for_adam(&model_b);
    let (loss_b, gn_b) = train_step_adam_batched(
      &mut model_b,
      &[(inputs.clone(), targets.clone())],
      &mut acc_b,
      &mut adam_b,
      1.0,
    );

    assert!(
      (loss_a - loss_b).abs() < 1e-6,
      "loss differs: {loss_a} vs {loss_b}"
    );
    assert!(
      (gn_a - gn_b).abs() < 1e-6,
      "grad norm differs: {gn_a} vs {gn_b}"
    );
    // Sanity: a sampled post-step parameter matches in both models.
    assert_eq!(
      model_a.final_norm.gamma.data, model_b.final_norm.gamma.data,
      "final_norm.gamma diverged after one step"
    );
  }

  /// `train_step_adam_batched` on two **distinct** windows must match a
  /// manually-constructed reference: forward+backward each window
  /// individually, average the per-window grads, clip the *averaged*
  /// grad, then take one Adam step.
  ///
  /// This is the test that pins down the multi-window contract beyond
  /// what the single-window equivalence test could reach. Failure modes:
  ///
  ///   - **Sum-instead-of-mean for loss**: returned loss would be
  ///     `l1 + l2`, not `(l1 + l2) / 2`.
  ///   - **Sum-instead-of-mean for gradients**: post-step parameters
  ///     drift from the reference because the optimizer was fed `g1+g2`,
  ///     not `(g1+g2)/2`. (Adam's update is *approximately* scale-
  ///     invariant w.r.t. gradient magnitude, but only approximately —
  ///     bias-correction factors and the `eps` term break exact
  ///     invariance, and clipping breaks it entirely.)
  ///   - **Reporting "average of per-window norms" instead of "norm of
  ///     averaged gradient"**: by Cauchy–Schwarz the two are different
  ///     in general, equal only when the gradients are colinear.
  ///   - **Clipping per-window inside the loop instead of once on the
  ///     averaged grad**: with `max_grad_norm` small enough to clip at
  ///     least one per-window grad, "average of clipped" ≠ "clip of
  ///     average," and the post-step model diverges.
  ///
  /// `max_grad_norm = 1.0` is intentionally small enough that the
  /// per-window grads from a fresh model on these inputs typically
  /// trigger clipping — that's what exercises the clip-placement
  /// property.
  #[test]
  fn train_step_adam_batched_averages_loss_and_grads_across_windows() {
    use crate::gpt::GptGrads;
    use crate::optimizer::Adam;
    use crate::rng::Rng;

    let vocab = 8;
    let context_len = 4;
    let max_grad_norm = 1.0;

    // Two identically-seeded models. `model_b` runs through
    // `train_step_adam_batched`; `model_ref` is driven by hand below.
    let mut model_b = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    let mut model_ref = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    model_b.randomize_weights(&mut Rng::new(42));
    model_ref.randomize_weights(&mut Rng::new(42));

    let mut adam_b = Adam::new(&model_b, 1e-3);
    let mut adam_ref = Adam::new(&model_ref, 1e-3);

    let tokens: Vec<usize> = (0..vocab).cycle().take(20).collect();
    let (in1, targ1) = sample_window(&tokens, 0, context_len);
    let (in2, targ2) = sample_window(&tokens, 7, context_len);

    // ---- Reference path: do exactly what the doc says, by hand. ----

    // Window 1
    let (logits1, cache1) = model_ref.forward(&in1);
    let l1 = cross_entropy(&logits1, &targ1);
    let d_logits1 = cross_entropy_backward(&logits1, &targ1);
    let g1 = model_ref.backward(&in1, &d_logits1, &cache1);

    // Window 2
    let (logits2, cache2) = model_ref.forward(&in2);
    let l2 = cross_entropy(&logits2, &targ2);
    let d_logits2 = cross_entropy_backward(&logits2, &targ2);
    let g2 = model_ref.backward(&in2, &d_logits2, &cache2);

    // Average the per-window grads (sum, then scale by 1/N).
    let mut avg_grads = GptGrads::zeros_for_adam(&model_ref);
    avg_grads.add_assign(&g1);
    avg_grads.add_assign(&g2);
    avg_grads.scale_in_place(0.5);

    // Clip the *averaged* grad once, then step.
    let ref_grad_norm = clip_grad_norm(&mut avg_grads, max_grad_norm);
    adam_ref.step(&mut model_ref, &avg_grads);
    let ref_loss = (l1 + l2) / 2.0;

    // ---- Function under test. ----
    let batch = vec![(in1.clone(), targ1.clone()), (in2.clone(), targ2.clone())];
    let mut acc_b = GptGrads::zeros_for_adam(&model_b);
    let (b_loss, b_grad_norm) =
      train_step_adam_batched(&mut model_b, &batch, &mut acc_b, &mut adam_b, max_grad_norm);

    assert!(
      (ref_loss - b_loss).abs() < 1e-5,
      "loss differs: ref={ref_loss} batched={b_loss}"
    );
    assert!(
      (ref_grad_norm - b_grad_norm).abs() < 1e-5,
      "grad_norm differs: ref={ref_grad_norm} batched={b_grad_norm}"
    );
    assert_eq!(
      model_ref.final_norm.gamma.data, model_b.final_norm.gamma.data,
      "final_norm.gamma diverged: clip-placement or grad-averaging is wrong"
    );
  }

  /// `train_step_adam_batched` must fully overwrite the caller-passed
  /// accumulator. Reusing one accumulator across consecutive calls must
  /// land in the same place as allocating a fresh accumulator each call.
  /// Concretely: the function is responsible for zeroing the accumulator
  /// at entry, so callers can hoist `GptGrads::zeros_for_adam` out of
  /// the training loop.
  ///
  /// Failure mode: if the function skips zeroing, the second call's
  /// gradients include leftover from the first call, and `model_reused`
  /// drifts from `model_fresh`.
  #[test]
  fn train_step_adam_batched_zeros_accumulator_at_entry() {
    use crate::optimizer::Adam;
    use crate::rng::Rng;

    let vocab = 8;
    let context_len = 4;

    let mut model_fresh = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    let mut model_reused = Gpt::new(vocab, context_len + 1, 8, 2, 16, 1);
    model_fresh.randomize_weights(&mut Rng::new(42));
    model_reused.randomize_weights(&mut Rng::new(42));

    let mut adam_fresh = Adam::new(&model_fresh, 1e-3);
    let mut adam_reused = Adam::new(&model_reused, 1e-3);

    let tokens: Vec<usize> = (0..vocab).cycle().take(20).collect();
    let batch1 = vec![sample_window(&tokens, 0, context_len)];
    let batch2 = vec![sample_window(&tokens, 5, context_len)];

    // `model_fresh`: brand-new accumulator allocated for each call.
    let mut acc = GptGrads::zeros_for_adam(&model_fresh);
    train_step_adam_batched(&mut model_fresh, &batch1, &mut acc, &mut adam_fresh, 1.0);
    let mut acc = GptGrads::zeros_for_adam(&model_fresh);
    train_step_adam_batched(&mut model_fresh, &batch2, &mut acc, &mut adam_fresh, 1.0);

    // `model_reused`: one accumulator threaded across both calls. It is
    // dirty on entry to the second call — the function must zero it.
    let mut acc = GptGrads::zeros_for_adam(&model_reused);
    train_step_adam_batched(&mut model_reused, &batch1, &mut acc, &mut adam_reused, 1.0);
    train_step_adam_batched(&mut model_reused, &batch2, &mut acc, &mut adam_reused, 1.0);

    assert_eq!(
      model_fresh.final_norm.gamma.data, model_reused.final_norm.gamma.data,
      "reusing the accumulator changed the result — function must zero at entry"
    );
    assert_eq!(
      model_fresh.output_proj.data, model_reused.output_proj.data,
      "reusing the accumulator changed the result — function must zero at entry"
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
