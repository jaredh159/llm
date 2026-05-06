use crate::gpt::Gpt;
use crate::tensor::Tensor;

/// Given a 1D tensor of probabilities (from softmax), return a random index
/// weighted by those probabilities.
///
/// `rand_value` is a float in [0, 1] — the source of randomness.
/// Passing it in explicitly keeps this function deterministic and testable.
pub fn sample(probs: &Tensor, rand_value: f32) -> usize {
  assert!(probs.shape.len() == 1);
  let mut sum = 0.0;
  for idx in 0..probs.dim(0) {
    sum += probs.data[idx];
    if sum > rand_value {
      return idx;
    }
  }
  return probs.dim(0) - 1;
}

/// Generate `num_tokens` new tokens, appending to `token_ids`.
pub fn generate(
  model: &Gpt,
  token_ids: &[usize],
  num_tokens: usize,
  rand_fn: &mut dyn FnMut() -> f32,
) -> Vec<usize> {
  let vocab_size = model.output_proj.dim(1);
  let mut sequence = token_ids.to_vec();

  for _ in 0..num_tokens {
    // 1. Run the model's forward pass on the current sequence
    let (logits, cache) = model.forward(&sequence);

    // 2. Extract the last row of logits (the prediction for the next token)
    let next_token_logits = logits.row(sequence.len() - 1);

    // 3. Reshape that row to [1, vocab_size] so softmax can operate on it
    let reshaped = next_token_logits.reshape(vec![1, vocab_size]);

    // 4. Apply softmax to get probabilities
    let probabilities = reshaped.softmax().reshape(vec![vocab_size]);

    // 5. Sample a token from the probability distribution and push
    sequence.push(sample(&probabilities, rand_fn()));
  }

  sequence
}

/// Generate up to `max_new_tokens`, stopping early if `eos_id` is sampled.
pub fn generate_until_eos(
  model: &Gpt,
  token_ids: &[usize],
  max_new_tokens: usize,
  eos_id: usize,
  rand_fn: &mut dyn FnMut() -> f32,
) -> Vec<usize> {
  let vocab_size = model.output_proj.dim(1);
  let mut sequence = token_ids.to_vec();

  for _ in 0..max_new_tokens {
    // 1. Run the model's forward pass on the current sequence
    let (logits, cache) = model.forward(&sequence);

    // 2. Extract the last row of logits (the prediction for the next token)
    let next_token_logits = logits.row(sequence.len() - 1);

    // 3. Reshape that row to [1, vocab_size] so softmax can operate on it
    let reshaped = next_token_logits.reshape(vec![1, vocab_size]);

    // 4. Apply softmax to get probabilities
    let probabilities = reshaped.softmax().reshape(vec![vocab_size]);

    // 5. Sample a token from the probability distribution and push
    let token_id = sample(&probabilities, rand_fn());

    sequence.push(token_id);

    if token_id == eos_id {
      return sequence;
    }
  }

  sequence
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn generate_produces_correct_number_of_tokens() {
    // vocab=3, context=8, d_model=2, 1 head, d_ff=2, 0 layers
    // With all-zero weights, logits are all zeros → softmax gives uniform [0.33, 0.33, 0.33]
    // With rand always returning 0.0, sample always picks token 0
    let model = Gpt::new(3, 8, 2, 1, 2, 0);
    let mut rand_fn = || 0.0_f32;
    let result = generate(&model, &[1], 4, &mut rand_fn);
    // Should return original token + 4 new tokens = 5 total
    assert_eq!(result.len(), 5);
    assert_eq!(result[0], 1); // original token preserved
  }

  #[test]
  fn generate_greedy_with_biased_projection() {
    // vocab=3, context=8, d_model=2, 1 head, d_ff=2, 0 layers
    let mut model = Gpt::new(3, 8, 2, 1, 2, 0);

    model.token_emb.set_weight(0, &[1.0, 3.0]);
    model.token_emb.set_weight(1, &[1.0, 3.0]);
    model.token_emb.set_weight(2, &[1.0, 3.0]);

    // After layer norm: [1.0, 3.0] → mean=2, std=1 → [-1.0, 1.0]
    // output_proj [d_model=2, vocab=3]: make column 2 get the highest logit
    // logits = [-1, 1] × proj
    //   token 0: -1*(-1) + 1*0 = 1
    //   token 1: -1*0 + 1*0 = 0
    //   token 2: -1*0 + 1*1 = 1  (tie with token 0)
    // To break the tie, make token 2 clearly dominant:
    //   token 0: -1*1 + 1*(-1) = -2
    //   token 1: -1*0 + 1*0 = 0
    //   token 2: -1*(-1) + 1*1 = 2
    model.output_proj = Tensor::new(
      vec![
        1.0, 0.0, -1.0, // row 0
        -1.0, 0.0, 1.0, // row 1
      ],
      vec![2, 3],
    );

    // softmax([−2, 0, 2]) → token 2 dominates (~0.87)
    // rand=0.5 → cumsum reaches token 2's bucket → picks token 2
    let mut rand_fn = || 0.5_f32;
    let result = generate(&model, &[0], 3, &mut rand_fn);
    assert_eq!(result.len(), 4);
    assert_eq!(result[1], 2);
    assert_eq!(result[2], 2);
    assert_eq!(result[3], 2);
  }

  #[test]
  fn generate_until_eos_stops_after_sampling_eos() {
    let eos_id = 2;
    let mut model = Gpt::new(3, 8, 2, 1, 2, 0);

    model.token_emb.set_weight(0, &[1.0, 3.0]);
    model.token_emb.set_weight(1, &[1.0, 3.0]);
    model.token_emb.set_weight(2, &[1.0, 3.0]);
    model.output_proj = Tensor::new(
      vec![
        1.0, 0.0, -1.0, // row 0
        -1.0, 0.0, 1.0, // row 1
      ],
      vec![2, 3],
    );

    let mut rand_fn = || 0.5_f32;
    let result = generate_until_eos(&model, &[0], 5, eos_id, &mut rand_fn);

    assert_eq!(result, vec![0, eos_id]);
  }

  #[test]
  fn sample_selects_highest_prob_with_low_rand() {
    // probs: [0.1, 0.7, 0.2] — token 1 has the highest probability
    let probs = Tensor::new(vec![0.1, 0.7, 0.2], vec![3]);
    // rand_value 0.0 should land in the first bucket that has probability
    assert_eq!(sample(&probs, 0.0), 0);
  }

  #[test]
  fn sample_walks_cumulative_distribution() {
    let probs = Tensor::new(vec![0.1, 0.7, 0.2], vec![3]);
    // rand = 0.05 → cumsum 0.1 > 0.05, pick token 0
    assert_eq!(sample(&probs, 0.05), 0);
    // rand = 0.15 → cumsum 0.1 < 0.15, cumsum 0.8 > 0.15, pick token 1
    assert_eq!(sample(&probs, 0.15), 1);
    // rand = 0.75 → cumsum 0.1 < 0.75, cumsum 0.8 > 0.75, pick token 1
    assert_eq!(sample(&probs, 0.75), 1);
    // rand = 0.85 → cumsum 0.1 < 0.85, cumsum 0.8 < 0.85, cumsum 1.0 > 0.85, pick token 2
    assert_eq!(sample(&probs, 0.85), 2);
  }

  #[test]
  fn sample_handles_deterministic_distribution() {
    // All probability on token 2
    let probs = Tensor::new(vec![0.0, 0.0, 1.0], vec![3]);
    assert_eq!(sample(&probs, 0.0), 2);
    assert_eq!(sample(&probs, 0.5), 2);
    assert_eq!(sample(&probs, 0.99), 2);
  }
}
