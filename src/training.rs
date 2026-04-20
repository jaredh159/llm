use crate::gpt::Gpt;
use crate::loss::*;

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

/// One full training step. Runs forward, computes cross-entropy loss,
/// runs backward to produce gradients, then applies `sgd_step` to every
/// parameter. Returns the loss computed *before* this step's update —
/// that's the number to track if you're watching the loss curve go down.
pub fn train_step(model: &mut Gpt, inputs: &[usize], targets: &[usize], lr: f32) -> f32 {
  let logits = model.forward(inputs);
  let loss = cross_entropy(&logits, targets);
  let d_logits = cross_entropy_backward(&logits, targets);
  let grads = model.backward(inputs, &d_logits);
  model.sgd_step(&grads, lr);
  loss
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::gpt::Gpt;
  use crate::loss::cross_entropy;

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

    let logits = model.forward(&inputs);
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
