#![allow(dead_code, unused_variables)]

#[derive(Debug, Clone)]
pub struct Tensor {
  data: Vec<f32>,
  shape: Vec<usize>,
  strides: Vec<usize>,
}

impl Tensor {
  /// Create a tensor from data and a shape.
  /// Panics if data.len() != shape elements product.
  pub fn new(data: Vec<f32>, shape: Vec<usize>) -> Self {
    assert!(shape.iter().product::<usize>() == data.len());
    Tensor {
      data,
      strides: shape
        .iter()
        .enumerate()
        .map(|(i, _)| shape[i + 1..].iter().product::<usize>())
        .collect(),
      shape,
    }
  }

  /// Create a tensor of all zeros with the given shape.
  pub fn zeros(shape: Vec<usize>) -> Self {
    let data = vec![0.0; shape.iter().product::<usize>()];
    Tensor::new(data, shape)
  }

  /// Create a tensor of all ones with the given shape.
  pub fn ones(shape: Vec<usize>) -> Self {
    let data = vec![1.0; shape.iter().product::<usize>()];
    Tensor::new(data, shape)
  }

  /// Returns the shape of the tensor.
  pub fn shape(&self) -> &[usize] {
    &self.shape
  }

  /// Returns the underlying data as a flat slice.
  pub fn data(&self) -> &[f32] {
    &self.data
  }

  /// Sets the element at the given coordinates.
  /// Panics if the number of indices doesn't match the rank,
  /// or if any index is out of bounds.
  pub fn set(&mut self, indices: &[usize], value: f32) {
    let index = self.index(indices);
    self.data[index] = value
  }

  /// Returns the element at the given coordinates.
  /// Panics if the number of indices doesn't match the rank,
  /// or if any index is out of bounds.
  pub fn get(&self, indices: &[usize]) -> f32 {
    self.data[self.index(indices)]
  }

  /// Extract a row from a 2D tensor, returning a 1D tensor.
  /// Panics if the tensor is not 2D or the row index is out of bounds.
  pub fn row(&self, index: usize) -> Tensor {
    assert!(self.shape.len() == 2);
    let row_len = self.shape[1];
    Tensor::new(
      self.data[index * row_len..index * row_len + row_len].to_vec(),
      vec![row_len],
    )
  }

  /// Element-wise subtraction. Panics if shapes don't match.
  pub fn sub(&self, other: &Tensor) -> Tensor {
    self.elem_wise_op(other, |(a, b)| a - b)
  }

  /// Element-wise multiplication. Panics if shapes don't match.
  pub fn mul(&self, other: &Tensor) -> Tensor {
    self.elem_wise_op(other, |(a, b)| a * b)
  }

  /// Element-wise addition. Panics if shapes don't match.
  pub fn add(&self, other: &Tensor) -> Tensor {
    self.elem_wise_op(other, |(a, b)| a + b)
  }

  /// Matrix multiplication. Both tensors must be 2D.
  /// [M, K] × [K, N] → [M, N]. Panics if inner dimensions don't match.
  pub fn matmul(&self, other: &Tensor) -> Tensor {
    assert!(self.shape.len() == 2 && other.shape.len() == 2);
    assert!(self.shape[1] == other.shape[0]);
    let mut t = Tensor::zeros(vec![self.shape[0], other.shape[1]]);
    for m in 0..self.shape[0] {
      for n in 0..other.shape[1] {
        let index = t.index(&[m, n]);
        for k in 0..self.shape[1] {
          t.data[index] += self.get(&[m, k]) * other.get(&[k, n]);
        }
      }
    }
    t
  }

  /// Transpose a 2D tensor (swap rows and columns).
  /// Panics if the tensor is not 2D.
  pub fn transpose(&self) -> Tensor {
    assert!(self.shape.len() == 2);
    let mut t = Tensor::zeros(vec![self.shape[1], self.shape[0]]);
    for i in 0..t.shape[0] {
      for j in 0..t.shape[1] {
        t.set(&[i, j], self.get(&[j, i]));
      }
    }
    t
  }

  /// Multiply every element by a scalar.
  pub fn scale(&self, scalar: f32) -> Tensor {
    Tensor::new(
      self.data.iter().map(|el| el * scalar).collect(),
      self.shape.clone(),
    )
  }

  fn elem_wise_op(&self, other: &Tensor, f: impl Fn((&f32, &f32)) -> f32) -> Tensor {
    assert!(self.shape() == other.shape());
    Tensor::new(
      self.data.iter().zip(&other.data).map(f).collect(),
      self.shape.clone(),
    )
  }

  fn index(&self, indices: &[usize]) -> usize {
    assert!(indices.len() == self.shape.len());
    let mut index = 0;
    for (i, dim) in indices.iter().enumerate() {
      index += self.strides[i] * dim;
    }
    index
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn new_1d_tensor() {
    let t = Tensor::new(vec![1.0, 2.0, 3.0], vec![3]);
    assert_eq!(t.shape(), &[3]);
    assert_eq!(t.data(), &[1.0, 2.0, 3.0]);
  }

  #[test]
  fn new_2d_tensor() {
    let t = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    assert_eq!(t.shape(), &[2, 3]);
    assert_eq!(t.data(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
  }

  #[test]
  #[should_panic]
  fn new_panics_on_shape_mismatch() {
    Tensor::new(vec![1.0, 2.0, 3.0], vec![2, 3]);
  }

  #[test]
  fn zeros_creates_correct_tensor() {
    let t = Tensor::zeros(vec![2, 3]);
    assert_eq!(t.shape(), &[2, 3]);
    assert_eq!(t.data(), &[0.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
  }

  #[test]
  fn ones_creates_correct_tensor() {
    let t = Tensor::ones(vec![3, 2]);
    assert_eq!(t.shape(), &[3, 2]);
    assert_eq!(t.data(), &[1.0, 1.0, 1.0, 1.0, 1.0, 1.0]);
  }

  #[test]
  fn scalar_tensor() {
    let t = Tensor::new(vec![42.0], vec![]);
    assert_eq!(t.shape(), &[] as &[usize]);
    assert_eq!(t.data(), &[42.0]);
  }

  #[test]
  fn get_2d_element() {
    // Flat data: [1, 2, 3, 4, 5, 6]
    // As 2x3 matrix:
    //   row 0: [1, 2, 3]
    //   row 1: [4, 5, 6]
    let t = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    assert_eq!(t.get(&[0, 0]), 1.0);
    assert_eq!(t.get(&[0, 2]), 3.0);
    assert_eq!(t.get(&[1, 0]), 4.0);
    assert_eq!(t.get(&[1, 2]), 6.0);
  }

  #[test]
  fn set_2d_element() {
    let mut t = Tensor::zeros(vec![2, 3]);
    t.set(&[0, 1], 5.0);
    t.set(&[1, 2], 9.0);
    assert_eq!(t.get(&[0, 1]), 5.0);
    assert_eq!(t.get(&[1, 2]), 9.0);
    assert_eq!(t.get(&[0, 0]), 0.0); // untouched
  }

  #[test]
  fn add_2d_tensors() {
    let a = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    let b = Tensor::new(vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0], vec![2, 3]);
    let c = a.add(&b);
    assert_eq!(c.shape(), &[2, 3]);
    assert_eq!(c.data(), &[11.0, 22.0, 33.0, 44.0, 55.0, 66.0]);
  }

  #[test]
  fn sub_and_mul_2d_tensors() {
    let a = Tensor::new(vec![10.0, 20.0, 30.0, 40.0], vec![2, 2]);
    let b = Tensor::new(vec![1.0, 2.0, 3.0, 4.0], vec![2, 2]);
    let diff = a.sub(&b);
    assert_eq!(diff.data(), &[9.0, 18.0, 27.0, 36.0]);
    let prod = a.mul(&b);
    assert_eq!(prod.data(), &[10.0, 40.0, 90.0, 160.0]);
  }

  #[test]
  fn scale_tensor() {
    let t = Tensor::new(vec![1.0, 2.0, 3.0, 4.0], vec![2, 2]);
    let scaled = t.scale(3.0);
    assert_eq!(scaled.shape(), &[2, 2]);
    assert_eq!(scaled.data(), &[3.0, 6.0, 9.0, 12.0]);
  }

  #[test]
  fn transpose_2d() {
    // [1, 2, 3]  →  [1, 4]
    // [4, 5, 6]     [2, 5]
    //               [3, 6]
    let t = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    let tt = t.transpose();
    assert_eq!(tt.shape(), &[3, 2]);
    assert_eq!(tt.data(), &[1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
  }

  #[test]
  fn matmul_3x2_times_2x3() {
    // Your pencil-and-paper problem!
    // A (3x2):     B (2x3):
    // [1, 2]       [5, 6, 7]
    // [3, 4]       [8, 9, 10]
    // [5, 6]
    let a = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![3, 2]);
    let b = Tensor::new(vec![5.0, 6.0, 7.0, 8.0, 9.0, 10.0], vec![2, 3]);
    let c = a.matmul(&b);
    assert_eq!(c.shape(), &[3, 3]);
    assert_eq!(
      c.data(),
      &[21.0, 24.0, 27.0, 47.0, 54.0, 61.0, 73.0, 84.0, 95.0]
    );
  }

  #[test]
  fn row_from_2d_tensor() {
    // [10, 20, 30]
    // [40, 50, 60]
    let t = Tensor::new(vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0], vec![2, 3]);
    let r0 = t.row(0);
    assert_eq!(r0.shape(), &[3]);
    assert_eq!(r0.data(), &[10.0, 20.0, 30.0]);
    let r1 = t.row(1);
    assert_eq!(r1.shape(), &[3]);
    assert_eq!(r1.data(), &[40.0, 50.0, 60.0]);
  }
}
