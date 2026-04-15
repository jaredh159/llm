//! Shared test utilities. Compiled only under `#[cfg(test)]`.

use crate::tensor::Tensor;

/// Compute the numerical gradient of a scalar function `f(x)` with respect
/// to every element of `x`, using the central-difference approximation
/// `(f(x+ε) - f(x-ε)) / 2ε`.
///
/// Returns a tensor of the same shape as `x`. This is a brute-force,
/// calculus-free gradient computed purely from the forward function — used
/// to independently verify that analytical backward functions are correct.
pub fn numerical_gradient(x: &Tensor, f: impl Fn(&Tensor) -> f32) -> Tensor {
  let epsilon = 1e-3_f32;
  let mut grad_data = vec![0.0_f32; x.data().len()];
  for i in 0..x.data().len() {
    // Perturb element i by +epsilon
    let mut plus_data = x.data().to_vec();
    plus_data[i] += epsilon;
    let plus = Tensor::new(plus_data, x.shape().to_vec());
    let f_plus = f(&plus);

    // Perturb element i by -epsilon
    let mut minus_data = x.data().to_vec();
    minus_data[i] -= epsilon;
    let minus = Tensor::new(minus_data, x.shape().to_vec());
    let f_minus = f(&minus);

    grad_data[i] = (f_plus - f_minus) / (2.0 * epsilon);
  }
  Tensor::new(grad_data, x.shape().to_vec())
}
