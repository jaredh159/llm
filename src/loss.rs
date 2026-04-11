use crate::tensor::Tensor;

/// Cross-entropy loss between predicted logits and target token IDs.
///
/// - `logits`: 2D tensor of shape `[seq_len, vocab_size]` — raw (un-softmaxed)
///   scores from the model's forward pass.
/// - `targets`: slice of length `seq_len` — the correct next-token ID at each
///   position.
///
/// Returns the scalar **mean** loss across all positions.
pub fn cross_entropy(logits: &Tensor, targets: &[usize]) -> f32 {
  println!("logits: {logits}");
  dbg!(targets);
  let mut sum = 0.0;
  let num_rows = logits.dim(0);
  // compute softmax over entire set of logits at once
  let probabilities = logits.softmax();
  println!("probabilities: {probabilities}");
  for (i, row) in probabilities.rows().enumerate() {
    let token_probability = row[targets[i]];
    println!("token_probability: {token_probability}");
    sum += -token_probability.ln();
  }
  sum / num_rows as f32
}

/// Gradient of `cross_entropy` with respect to the logits.
///
/// Returns a tensor the same shape as `logits` (`[seq_len, vocab_size]`)
/// containing `dL/dlogits` — the first step of backpropagation.
///
/// For cross-entropy composed with softmax, the gradient has a famously clean
/// closed form:
///
/// ```text
///     dL/dlogits = (softmax(logits) - onehot(targets)) / n
/// ```
///
/// where `n = seq_len` (the number of positions we averaged the loss over).
/// Every row is the predicted probability distribution minus a one-hot vector
/// with 1.0 at the correct token slot. The `/ n` factor comes from the mean
/// in `cross_entropy`.
pub fn cross_entropy_backward(logits: &Tensor, targets: &[usize]) -> Tensor {
  let mut grad = logits.softmax();
  println!("softmax {grad}");
  let row_len = grad.dim(1);
  for (row_idx, &target) in targets.iter().enumerate() {
    grad.data[row_idx * row_len + target] -= 1.0; // <-- onehot
  }
  println!("before scale {grad}");
  let scaled = grad.scale(1.0 / targets.len() as f32);
  println!("after scale {scaled}");
  scaled
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cross_entropy_uniform_logits() {
    // Single position, vocab of 3, all-zero logits.
    // softmax([0, 0, 0]) → [1/3, 1/3, 1/3]
    // loss = -log(1/3) ≈ 1.0986123
    // mean over 1 position = 1.0986123
    let logits = Tensor::new(vec![0.0, 0.0, 0.0], vec![1, 3]);
    let targets = [1];
    let loss = cross_entropy(&logits, &targets);
    assert!((loss - 1.0986123).abs() < 1e-5, "got {loss}");
  }

  #[test]
  fn cross_entropy_backward_single_position() {
    // Simplest case: 1 position, vocab of 3, uniform logits, target = 1.
    //
    //   softmax([0, 0, 0]) = [1/3, 1/3, 1/3]
    //   onehot(1)          = [  0,   1,   0]
    //   n = 1 (one position, /n is a no-op)
    //
    //   grad = softmax - onehot
    //        = [1/3 - 0, 1/3 - 1, 1/3 - 0]
    //        = [1/3, -2/3, 1/3]
    //
    // Sanity interpretation: push logit[0] down slightly, push logit[1] UP
    // strongly (it's the correct answer and got only 1/3 probability), push
    // logit[2] down slightly. Gradients at incorrect slots are positive
    // (descent will decrease them), gradient at the correct slot is negative
    // (descent will increase it).
    let logits = Tensor::new(vec![0.0, 0.0, 0.0], vec![1, 3]);
    let targets = [1];
    let grad = cross_entropy_backward(&logits, &targets);
    assert_eq!(grad.shape(), &[1, 3]);
    let data = grad.data();
    let third = 1.0 / 3.0;
    assert!((data[0] - third).abs() < 1e-5, "got {}", data[0]);
    assert!((data[1] - (-2.0 / 3.0)).abs() < 1e-5, "got {}", data[1]);
    assert!((data[2] - third).abs() < 1e-5, "got {}", data[2]);
  }

  #[test]
  fn cross_entropy_backward_averages_across_positions() {
    // Two positions, vocab of 2, so n = 2 and the /n factor actually matters.
    //
    // Row 0: logits [0.0, 0.0], target = 0
    //   softmax = [0.5, 0.5]
    //   onehot(0) = [1, 0]
    //   softmax - onehot = [-0.5, 0.5]
    //   / n (n=2) → [-0.25, 0.25]
    //
    // Row 1: logits [0.0, 0.0], target = 1
    //   softmax = [0.5, 0.5]
    //   onehot(1) = [0, 1]
    //   softmax - onehot = [0.5, -0.5]
    //   / n (n=2) → [0.25, -0.25]
    //
    // Full gradient tensor:
    //   [[-0.25,  0.25],
    //    [ 0.25, -0.25]]
    let logits = Tensor::new(vec![0.0, 0.0, 0.0, 0.0], vec![2, 2]);
    let targets = [0, 1];
    let grad = cross_entropy_backward(&logits, &targets);
    assert_eq!(grad.shape(), &[2, 2]);
    let data = grad.data();
    assert!((data[0] - -0.25).abs() < 1e-5, "got {}", data[0]);
    assert!((data[1] - 0.25).abs() < 1e-5, "got {}", data[1]);
    assert!((data[2] - 0.25).abs() < 1e-5, "got {}", data[2]);
    assert!((data[3] - -0.25).abs() < 1e-5, "got {}", data[3]);
  }

  /// Compute the numerical gradient of a scalar function `f(logits)` with
  /// respect to every element of `logits`, using the central-difference
  /// approximation `(f(x+ε) - f(x-ε)) / 2ε`.
  ///
  /// Returns a tensor of the same shape as `logits`. This is a brute-force,
  /// calculus-free gradient computed purely from the forward function — used
  /// here to independently verify that analytical backward functions are
  /// correct.
  fn numerical_gradient(logits: &Tensor, f: impl Fn(&Tensor) -> f32) -> Tensor {
    let epsilon = 1e-3_f32;
    let mut grad_data = vec![0.0_f32; logits.data().len()];
    for i in 0..logits.data().len() {
      // Perturb element i by +epsilon
      let mut plus_data = logits.data().to_vec();
      plus_data[i] += epsilon;
      let plus = Tensor::new(plus_data, logits.shape().to_vec());
      let f_plus = f(&plus);

      // Perturb element i by -epsilon
      let mut minus_data = logits.data().to_vec();
      minus_data[i] -= epsilon;
      let minus = Tensor::new(minus_data, logits.shape().to_vec());
      let f_minus = f(&minus);

      grad_data[i] = (f_plus - f_minus) / (2.0 * epsilon);
    }
    Tensor::new(grad_data, logits.shape().to_vec())
  }

  #[test]
  fn cross_entropy_backward_matches_numerical_gradient() {
    // Use non-trivial logits so that every element has a non-obvious gradient.
    // 3 positions, vocab of 4. Targets are an arbitrary mix.
    let logits = Tensor::new(
      vec![
        0.5, -1.2, 2.0, 0.3, // row 0
        -0.5, 0.8, 1.1, -0.7, // row 1
        1.5, 0.0, -0.3, 0.9, // row 2
      ],
      vec![3, 4],
    );
    let targets = [2_usize, 0, 3];

    // Analytical gradient from our hand-derived formula.
    let analytical = cross_entropy_backward(&logits, &targets);

    // Numerical gradient: only uses cross_entropy (the forward function).
    let numerical = numerical_gradient(&logits, |x| cross_entropy(x, &targets));

    assert_eq!(analytical.shape(), numerical.shape());
    for (i, (a, n)) in analytical.data().iter().zip(numerical.data().iter()).enumerate() {
      assert!(
        (a - n).abs() < 1e-3,
        "mismatch at index {i}: analytical={a}, numerical={n}"
      );
    }
  }

  #[test]
  fn cross_entropy_averages_across_positions() {
    // Two positions, vocab of 2.
    // Row 0: logits [10.0, 0.0] — model is extremely confident token 0 is next.
    //   softmax ≈ [~1.0, ~0.0]
    //   target = 0 (correct!) → -ln(~1.0) ≈ 0.0
    // Row 1: logits [0.0, 10.0] — model is extremely confident token 1 is next.
    //   softmax ≈ [~0.0, ~1.0]
    //   target = 0 (WRONG — true answer was token 0) → -ln(~0.0) ≈ 10.0
    // Mean across 2 positions ≈ (0.0 + 10.0) / 2 = 5.0
    let logits = Tensor::new(vec![10.0, 0.0, 0.0, 10.0], vec![2, 2]);
    let targets = [0, 0];
    let loss = cross_entropy(&logits, &targets);
    assert!((loss - 5.0).abs() < 1e-3, "got {loss}");
  }
}
