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
    //   - everything downstream propagates zeWhat I want you to do now is: assuming that a migration has run on the keychain table, adding a brand underscore color field, which is nullable text, I want you to write a SQL file in the root that would update all of these each one of these to have the brand color that we have in the throwaway HTML script. ros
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
