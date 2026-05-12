#![allow(dead_code, unused_variables)]

use std::fmt;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Tensor {
  pub(crate) data: Vec<f32>,
  pub(crate) shape: Vec<usize>,
  pub(crate) strides: Vec<usize>,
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

  /// Create a tensor filled with samples drawn from the normal
  /// distribution `N(0, std²)` — mean 0, standard deviation `std`.
  /// Used for initializing model weights so they aren't all zero
  /// (which would freeze training at a degenerate fixed point).
  ///
  /// `rng` is taken `&mut` so successive calls advance the same
  /// stream — call sites can pass one `Rng` to initialize many
  /// tensors and stay deterministic across the whole sequence.
  pub fn randn(shape: Vec<usize>, std: f32, rng: &mut crate::rng::Rng) -> Self {
    Tensor::new(
      (0..shape.iter().product())
        .map(|_| rng.next_gaussian() * std)
        .collect(),
      shape,
    )
  }

  pub fn randomize(&mut self, std: f32, rng: &mut crate::rng::Rng) {
    for x in &mut self.data {
      *x = rng.next_gaussian() * std;
    }
  }

  /// Returns the shape of the tensor.
  pub fn shape(&self) -> &[usize] {
    &self.shape
  }

  /// Returns the underlying data as a flat slice.
  pub fn data(&self) -> &[f32] {
    &self.data
  }

  /// Returns the size of the given dimension.
  pub fn dim(&self, dim: usize) -> usize {
    self.shape[dim]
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

  /// Reshape the tensor to a new shape. Total number of elements must stay the same.
  /// Returns a new tensor with the same data but different shape.
  pub fn reshape(&self, new_shape: Vec<usize>) -> Tensor {
    assert!(self.data.len() == new_shape.iter().product::<usize>());
    Tensor::new(self.data.clone(), new_shape)
  }

  /// Extract a row from a 2D tensor, returning a 1D tensor.
  /// Panics if the tensor is not 2D or the row index is out of bounds.
  pub fn row(&self, index: usize) -> Tensor {
    assert!(self.shape.len() == 2);
    let row_len = self.dim(1);
    Tensor::new(
      self.data[index * row_len..index * row_len + row_len].to_vec(),
      vec![row_len],
    )
  }

  pub fn rows(&self) -> impl Iterator<Item = &[f32]> {
    assert!(self.shape.len() == 2);
    let row_len = self.dim(1);
    self.data.chunks(row_len)
  }

  /// Extract a range of columns from a 2D tensor.
  /// Returns a new tensor of shape [num_rows, end - start].
  /// Panics if not 2D or column indices are out of bounds.
  pub fn slice_cols(&self, start: usize, end: usize) -> Tensor {
    assert!(self.shape.len() == 2);
    let num_rows = self.dim(0);
    let mut data = Vec::with_capacity(num_rows * (end - start));
    for row in self.rows() {
      for i in start..end {
        data.push(row[i]);
      }
    }
    Tensor::new(data, vec![num_rows, end - start])
  }

  /// Gradient of `slice_cols` with respect to its input.
  ///
  /// Given `Y = X.slice_cols(start, end)` where `X` has shape `[M, N]` and
  /// `Y` has shape `[M, end - start]`, plus an upstream gradient `dL/dY`,
  /// returns `dL/dX` of shape `[M, N]`.
  ///
  /// Columns outside `start..end` had zero effect on the output, so their
  /// gradients are 0. Columns inside `start..end` were passed through
  /// unchanged (derivative 1), so their gradients equal the upstream gradient.
  ///
  /// In effect: zero-pad `dL/dY` back to the original width, placing it at
  /// columns `start..start + dL/dY.dim(1)`.
  ///
  /// - `d_output`:      the upstream gradient `dL/dY`, shape `[M, end - start]`.
  /// - `original_cols`: the number of columns `N` in the original input `X`.
  /// - `start`:         the column offset where the slice began.
  ///
  /// Returns `d_input` of shape `[M, original_cols]`.
  pub fn slice_cols_backward(d_output: &Tensor, original_cols: usize, start: usize) -> Tensor {
    let mut out = Tensor::zeros(vec![d_output.dim(0), original_cols]);
    let num_rows = d_output.dim(0);
    let end = start + d_output.dim(1);
    for row_idx in 0..num_rows {
      for col_idx in start..end {
        out.data[row_idx * original_cols + col_idx] = d_output.get(&[row_idx, col_idx - start]);
      }
    }
    out
  }

  /// Concatenate multiple 2D tensors along columns (axis 1).
  /// All tensors must have the same number of rows.
  /// E.g. two [3, 2] tensors → one [3, 4] tensor.
  pub fn concat_cols(tensors: &[Tensor]) -> Tensor {
    let num_rows = tensors[0].dim(0);
    let num_result_cols = tensors
      .iter()
      .map(|t| {
        assert!(t.shape().len() == 2);
        assert!(t.dim(0) == num_rows);
        t.dim(1)
      })
      .sum::<usize>();
    let mut result = Tensor::zeros(vec![num_rows, num_result_cols]);
    let mut t_offset = 0;
    for tensor in tensors {
      for row_idx in 0..tensor.dim(0) {
        for col_idx in 0..tensor.dim(1) {
          result.set(
            &[row_idx, t_offset + col_idx],
            tensor.get(&[row_idx, col_idx]),
          );
        }
      }

      t_offset += tensor.dim(1);
    }
    result
  }

  /// Gradient of `concat_cols` with respect to each of its input tensors.
  ///
  /// Given that the forward `concat_cols` glued `N` tensors side by side into
  /// one wide matrix, the backward slices the upstream gradient back apart —
  /// one chunk per original tensor.
  ///
  /// Each column of the concatenated output came from exactly one input tensor
  /// with derivative 1, so the gradient for input `k` is just the slice of
  /// `dL/dout` corresponding to its columns.
  ///
  /// - `d_output`:  the upstream gradient, shape `[M, total_cols]`.
  /// - `col_sizes`: the number of columns in each original tensor, in order.
  ///                Must sum to `d_output.dim(1)`.
  ///
  /// Returns a `Vec<Tensor>`, one per original input, with shapes
  /// `[M, col_sizes[0]]`, `[M, col_sizes[1]]`, etc.
  pub fn concat_cols_backward(d_output: &Tensor, col_sizes: &[usize]) -> Vec<Tensor> {
    // col_sizes.iter().map(|col_size| )
    let mut out = Vec::with_capacity(col_sizes.len());
    let mut acc = 0;
    for col_size in col_sizes {
      out.push(d_output.slice_cols(acc, acc + *col_size));
      acc += col_size;
    }
    out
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

  pub fn add_assign(&mut self, other: &Tensor) {
    self.in_place_elem_wise_op(other, |(a, b)| a + b)
  }

  pub fn scale_in_place(&mut self, scalar: f32) {
    for i in 0..self.data.len() {
      self.data[i] = self.data[i] * scalar;
    }
  }

  pub fn zero_in_place(&mut self) {
    self.data.fill(0.0);
  }

  fn in_place_elem_wise_op(&mut self, other: &Tensor, f: impl Fn((&f32, &f32)) -> f32) {
    assert!(self.shape() == other.shape());
    for i in 0..self.data.len() {
      self.data[i] = f((&self.data[i], &other.data[i]));
    }
  }

  /// Apply softmax to each row of a 2D tensor.
  /// Each row becomes a probability distribution (all positive, sums to 1).
  pub fn softmax(&self) -> Tensor {
    assert!(self.shape.len() == 2);
    let mut data = Vec::with_capacity(self.data.len());
    for row in self.rows() {
      let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
      let row_exp: Vec<_> = row.iter().copied().map(|v| (v - max).exp()).collect();
      let sum = row_exp.iter().sum::<f32>();
      data.extend(row_exp.iter().copied().map(|v| v / sum));
    }
    Tensor::new(data, self.shape.to_vec())
  }

  /// Gradient of row-wise `softmax` with respect to its input.
  ///
  /// Given `s = softmax(x)` (row-wise over a 2D tensor) and an upstream gradient
  /// `dL/ds`, returns `dL/dx`.
  ///
  /// Each row of softmax depends on every element in that row (because of the
  /// sum in the denominator), so the per-row Jacobian is a dense `N × N` matrix.
  /// But the Jacobian-vector product collapses cleanly — for each row:
  ///
  /// ```text
  ///     c       = Σ_i  (dL/ds_i · s_i)       (a scalar, one per row)
  ///     dL/dx_j = s_j · ( dL/ds_j − c )
  /// ```
  ///
  /// So per row: compute one dot product, then an element-wise pass. No
  /// Jacobian matrix ever needs to be built.
  ///
  /// Expressed in terms of the softmax **output** `s` rather than the input `x`
  /// because the collapsed formula only references `s` — and in practice the
  /// caller will already have `s` from the forward pass.
  ///
  /// - `softmax_output`: the tensor `s = softmax(x)` from the forward pass.
  /// - `d_output`:       the upstream gradient `dL/ds`, same shape as `softmax_output`.
  ///
  /// Returns `d_input` with the same shape as `softmax_output`.
  pub fn softmax_backward(softmax_output: &Tensor, d_output: &Tensor) -> Tensor {
    let mut data = vec![];
    for (d_output_row, softmax_output_row) in d_output.rows().zip(softmax_output.rows()) {
      let c = d_output_row
        .iter()
        .zip(softmax_output_row)
        .map(|(o, s)| o * s)
        .sum::<f32>();
      data.extend(
        d_output_row
          .iter()
          .zip(softmax_output_row)
          .map(|(o, s)| s * (o - c)),
      );
    }

    Tensor::new(data, softmax_output.shape().to_vec())
  }

  /// Matrix multiplication. Both tensors must be 2D.
  /// [M, K] × [K, N] → [M, N]. Panics if inner dimensions don't match.
  pub fn matmul(&self, other: &Tensor) -> Tensor {
    assert!(self.shape.len() == 2 && other.shape.len() == 2);
    assert!(self.shape[1] == other.shape[0]);
    let m_dim = self.shape[0];
    let k_dim = self.shape[1];
    let n_dim = other.shape[1];
    let mut t = Tensor::zeros(vec![m_dim, n_dim]);
    // Loop order m,k,n (not m,n,k) so the inner n-loop walks contiguous
    // runs of `other` and the output. With m,n,k the inner loop strides
    // `n_dim` through `other`, blowing the cache at scale.
    for m in 0..m_dim {
      let a_row_base = m * k_dim;
      let c_row_base = m * n_dim;
      for k in 0..k_dim {
        let a_mk = self.data[a_row_base + k];
        let b_row_base = k * n_dim;
        for n in 0..n_dim {
          t.data[c_row_base + n] += a_mk * other.data[b_row_base + n];
        }
      }
    }
    t
  }

  /// Gradient of `matmul` with respect to its two inputs.
  ///
  /// Given `Y = A @ B` and an upstream gradient `dL/dY`, returns
  /// `(dL/dA, dL/dB)` — the gradients with respect to each input of the matmul.
  ///
  /// The formulas (derived from the chain rule, with a lot of Jacobian algebra
  /// that collapses into two clean matmuls):
  ///
  /// ```text
  ///     dL/dA = dL/dY  @  B^T     (shape matches A)
  ///     dL/dB = A^T    @  dL/dY   (shape matches B)
  /// ```
  ///
  /// - `a`: the left operand of the original matmul, shape `[M, K]`.
  /// - `b`: the right operand of the original matmul, shape `[K, N]`.
  /// - `d_output`: the upstream gradient `dL/dY`, shape `[M, N]`.
  ///
  /// Returns `(d_a, d_b)` where `d_a` has shape `[M, K]` and `d_b` has shape `[K, N]`.
  pub fn matmul_backward(a: &Tensor, b: &Tensor, d_output: &Tensor) -> (Tensor, Tensor) {
    (
      d_output.matmul(&b.transpose()),
      a.transpose().matmul(d_output),
    )
  }

  /// Gradient of element-wise `add` with respect to its two inputs.
  ///
  /// Given `y = a + b` and an upstream gradient `dL/dy`, returns `(dL/da, dL/db)`.
  ///
  /// Because each output element depends on its corresponding input elements with
  /// derivative 1, the chain rule collapses to the identity: both downstream
  /// gradients are equal to the upstream gradient.
  ///
  /// ```text
  ///     dL/da = dL/dy
  ///     dL/db = dL/dy
  /// ```
  ///
  /// Note that neither `a` nor `b` is needed — the operation has no dependence
  /// on its inputs' values, only their (matching) shapes, which are implicit in
  /// `d_output`.
  ///
  /// - `d_output`: the upstream gradient `dL/dy`.
  ///
  /// Returns `(d_a, d_b)`, each with the same shape as `d_output`.
  pub fn add_backward(d_output: &Tensor) -> (Tensor, Tensor) {
    (d_output.clone(), d_output.clone())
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

  /// Gradient of `transpose` with respect to its input.
  ///
  /// Given `Y = X^T` and an upstream gradient `dL/dY`, returns `dL/dX`.
  ///
  /// `transpose` is a pure rearrangement — each output element comes from
  /// exactly one input element with derivative 1 — so the gradient at input
  /// position `[i, j]` is just the upstream gradient at output position
  /// `[j, i]`. Which is itself another transpose:
  ///
  /// ```text
  ///     dL/dX = (dL/dY)^T
  /// ```
  ///
  /// The general rule for any "just moves elements around" op: **the backward
  /// is the forward applied in reverse.** (This is why `transpose_backward`
  /// doesn't need the original input.)
  ///
  /// - `d_output`: the upstream gradient `dL/dY`.
  ///
  /// Returns `d_input` with the transposed shape of `d_output`.
  pub fn transpose_backward(d_output: &Tensor) -> Tensor {
    d_output.transpose()
  }

  /// Multiply every element by a scalar.
  pub fn scale(&self, scalar: f32) -> Tensor {
    Tensor::new(
      self.data.iter().map(|el| el * scalar).collect(),
      self.shape.clone(),
    )
  }

  /// Gradient of `scale` with respect to its tensor input.
  ///
  /// Given `y = α · x` (where α is a plain `f32` constant, not a learnable
  /// parameter) and an upstream gradient `dL/dy`, returns `dL/dx`.
  ///
  /// The local derivative is element-wise constant: `dy_i/dx_i = α`. So by
  /// the chain rule:
  ///
  /// ```text
  ///     dL/dx = α · dL/dy
  /// ```
  ///
  /// Only one gradient is returned because `α` isn't a learnable parameter —
  /// it's a hardcoded constant (e.g. `1/sqrt(d_k)` inside attention), so we
  /// don't need a `dL/dα`. The backward doesn't need the original `x` either,
  /// since the formula doesn't reference it — only the scalar we multiplied by.
  ///
  /// - `d_output`: the upstream gradient `dL/dy`.
  /// - `scalar`:   the same `α` that was used in the forward `scale` call.
  ///
  /// Returns `d_input` with the same shape as `d_output`.
  pub fn scale_backward(d_output: &Tensor, scalar: f32) -> Tensor {
    d_output.scale(scalar)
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

impl fmt::Display for Tensor {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self.shape.len() {
      0 => write!(f, "{:.3}", self.data[0]),
      1 => {
        write!(f, "[")?;
        for (i, v) in self.data.iter().enumerate() {
          if i > 0 {
            write!(f, ", ")?;
          }
          write!(f, "{v:>8.3}")?;
        }
        write!(f, "]")
      }
      2 => {
        let rows = self.shape[0];
        let cols = self.shape[1];
        writeln!(f, "Tensor [{rows}x{cols}]:")?;
        for r in 0..rows {
          write!(f, "  [")?;
          for c in 0..cols {
            if c > 0 {
              write!(f, ", ")?;
            }
            write!(f, "{:>8.3}", self.data[r * cols + c])?;
          }
          if r < rows - 1 {
            writeln!(f, "]")?;
          } else {
            write!(f, "]")?;
          }
        }
        Ok(())
      }
      _ => {
        write!(f, "Tensor {:?} [", self.shape)?;
        for (i, v) in self.data.iter().enumerate().take(20) {
          if i > 0 {
            write!(f, ", ")?;
          }
          write!(f, "{v:.3}")?;
        }
        if self.data.len() > 20 {
          write!(f, ", ...")?;
        }
        write!(f, "]")
      }
    }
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
  fn reshape_tensor() {
    let t = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0], vec![2, 3]);
    let r = t.reshape(vec![3, 2]);
    assert_eq!(r.shape(), &[3, 2]);
    assert_eq!(r.data(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);

    // 1D to 2D
    let t2 = Tensor::new(vec![1.0, 2.0, 3.0], vec![3]);
    let r2 = t2.reshape(vec![1, 3]);
    assert_eq!(r2.shape(), &[1, 3]);
    assert_eq!(r2.data(), &[1.0, 2.0, 3.0]);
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
  fn slice_cols_from_2d_tensor() {
    // [1, 2, 3, 4]
    // [5, 6, 7, 8]
    let t = Tensor::new(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0], vec![2, 4]);
    // Grab columns 1..3 (i.e. columns 1 and 2)
    let sliced = t.slice_cols(1, 3);
    assert_eq!(sliced.shape(), &[2, 2]);
    assert_eq!(sliced.data(), &[2.0, 3.0, 6.0, 7.0]);
    // Grab first 2 columns
    let first = t.slice_cols(0, 2);
    assert_eq!(first.shape(), &[2, 2]);
    assert_eq!(first.data(), &[1.0, 2.0, 5.0, 6.0]);
    // Grab last 2 columns
    let last = t.slice_cols(2, 4);
    assert_eq!(last.shape(), &[2, 2]);
    assert_eq!(last.data(), &[3.0, 4.0, 7.0, 8.0]);
  }

  #[test]
  fn concat_cols_two_tensors() {
    // [1, 2]  concat  [5, 6]  →  [1, 2, 5, 6]
    // [3, 4]          [7, 8]     [3, 4, 7, 8]
    let a = Tensor::new(vec![1.0, 2.0, 3.0, 4.0], vec![2, 2]);
    let b = Tensor::new(vec![5.0, 6.0, 7.0, 8.0], vec![2, 2]);
    let c = Tensor::concat_cols(&[a, b]);
    assert_eq!(c.shape(), &[2, 4]);
    assert_eq!(c.data(), &[1.0, 2.0, 5.0, 6.0, 3.0, 4.0, 7.0, 8.0]);
  }

  #[test]
  fn concat_cols_backward_slices_gradient_back_apart() {
    // Forward: concat_cols([A, B, C]) where
    //   A = [[1, 2],     B = [[5]],     C = [[8, 9]]
    //        [3, 4]]          [6]]           [10, 11]]
    //
    //   result = [[1, 2, 5, 8, 9],
    //             [3, 4, 6, 10, 11]]     (shape [2, 5])
    //
    // Upstream gradient:
    //   dL/dout = [[10, 20, 30, 40, 50],
    //              [60, 70, 80, 90, 100]]   (shape [2, 5])
    //
    // Backward slices it back into chunks of width [2, 1, 2]:
    //
    //   dL/dA = [[10, 20],      dL/dB = [[30],      dL/dC = [[40, 50],
    //            [60, 70]]               [80]]                [90, 100]]
    let d_output = Tensor::new(
      vec![10.0, 20.0, 30.0, 40.0, 50.0, 60.0, 70.0, 80.0, 90.0, 100.0],
      vec![2, 5],
    );
    let grads = Tensor::concat_cols_backward(&d_output, &[2, 1, 2]);
    assert_eq!(grads.len(), 3);
    assert_eq!(grads[0].shape(), &[2, 2]);
    assert_eq!(grads[0].data(), &[10.0, 20.0, 60.0, 70.0]);
    assert_eq!(grads[1].shape(), &[2, 1]);
    assert_eq!(grads[1].data(), &[30.0, 80.0]);
    assert_eq!(grads[2].shape(), &[2, 2]);
    assert_eq!(grads[2].data(), &[40.0, 50.0, 90.0, 100.0]);
  }

  #[test]
  fn slice_cols_backward_zero_pads_gradient_back_to_original_width() {
    // Forward: X = [[1, 2, 3, 4],       slice_cols(1, 3) produces:
    //               [5, 6, 7, 8]]       Y = [[2, 3],
    //                                        [6, 7]]
    //
    // Upstream gradient:
    //
    //   dL/dY = [[10, 20],
    //            [30, 40]]               (shape [2, 2])
    //
    // Backward: place dL/dY at columns 1..3, zeros elsewhere.
    //
    //   dL/dX = [[ 0, 10, 20,  0],
    //            [ 0, 30, 40,  0]]       (shape [2, 4])
    let d_output = Tensor::new(vec![10.0, 20.0, 30.0, 40.0], vec![2, 2]);
    let d_input = Tensor::slice_cols_backward(&d_output, 4, 1);
    assert_eq!(d_input.shape(), &[2, 4]);
    assert_eq!(
      d_input.data(),
      &[0.0, 10.0, 20.0, 0.0, 0.0, 30.0, 40.0, 0.0]
    );
  }

  #[test]
  fn transpose_backward_is_just_another_transpose() {
    // Forward:  X = [[1, 2, 3],         Y = X^T = [[1, 4],
    //                [4, 5, 6]]                    [2, 5],
    //                                              [3, 6]]
    //
    // Pretend the upstream gradient dL/dY is:
    //
    //   dY = [[10, 40],
    //         [20, 50],
    //         [30, 60]]                  (shape [3, 2], matches Y)
    //
    // Then dL/dX = (dL/dY)^T:
    //
    //   dX = [[10, 20, 30],
    //         [40, 50, 60]]              (shape [2, 3], matches X)
    //
    // Note the element at dY[i,j] ends up at dX[j,i] — exactly the inverse
    // of the forward's position mapping.
    let d_output = Tensor::new(vec![10.0, 40.0, 20.0, 50.0, 30.0, 60.0], vec![3, 2]);
    let d_input = Tensor::transpose_backward(&d_output);
    assert_eq!(d_input.shape(), &[2, 3]);
    assert_eq!(d_input.data(), &[10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);
  }

  #[test]
  fn softmax_backward_two_rows_hand_computed() {
    // Two rows, independent. We pretend the softmax forward has already been
    // run and we were handed these outputs — softmax_backward never looks at
    // the input x, only at s = softmax(x).
    //
    // Row 0:  s  = [0.5, 0.25, 0.25]    (a valid prob distribution, sums to 1)
    //         dy = [2.0, 4.0, 8.0]      (upstream gradient)
    //
    //   c = 0.5*2 + 0.25*4 + 0.25*8 = 1 + 1 + 2 = 4
    //   dx_0 = 0.5  * (2 - 4) = -1.0
    //   dx_1 = 0.25 * (4 - 4) =  0.0
    //   dx_2 = 0.25 * (8 - 4) =  1.0
    //
    //   row 0 d_input = [-1.0, 0.0, 1.0]
    //
    //   Sanity check: the row sums to 0. That's a general property of
    //   softmax_backward — the output gradients of any row always sum to
    //   zero, because softmax outputs live on a simplex (they're constrained
    //   to sum to 1), so there's no direction in input-space that shifts all
    //   outputs uniformly.
    //
    // Row 1:  s  = [0.25, 0.5, 0.25]    (different distribution from row 0)
    //         dy = [1.0, 1.0, 1.0]      (a uniform upstream gradient)
    //
    //   c = 0.25 + 0.5 + 0.25 = 1
    //   dx_j = s_j * (1 - 1) = 0  for every j
    //
    //   row 1 d_input = [0.0, 0.0, 0.0]
    //
    //   This is the extreme case of the simplex property: if you push every
    //   output of a softmax by the *same* amount, the softmax input doesn't
    //   change at all — so the gradient is zero. A free cross-check that
    //   row 1 is being handled independently of row 0.
    let softmax_output = Tensor::new(vec![0.5, 0.25, 0.25, 0.25, 0.5, 0.25], vec![2, 3]);
    let d_output = Tensor::new(vec![2.0, 4.0, 8.0, 1.0, 1.0, 1.0], vec![2, 3]);
    let d_input = Tensor::softmax_backward(&softmax_output, &d_output);
    assert_eq!(d_input.shape(), &[2, 3]);
    assert_eq!(d_input.data(), &[-1.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
  }

  #[test]
  fn scale_backward_scales_upstream_gradient_by_same_constant() {
    // Forward:   y = 0.5 · x   (imagine x was some tensor; its value
    //                           doesn't matter for the backward)
    //
    // Upstream gradient:
    //
    //   dL/dy = [[2.0, 4.0, 6.0],
    //            [8.0, 10.0, 12.0]]
    //
    // Local derivative is 0.5 everywhere, so:
    //
    //   dL/dx = 0.5 · dL/dy
    //         = [[1.0, 2.0, 3.0],
    //            [4.0, 5.0, 6.0]]
    let d_output = Tensor::new(vec![2.0, 4.0, 6.0, 8.0, 10.0, 12.0], vec![2, 3]);
    let d_input = Tensor::scale_backward(&d_output, 0.5);
    assert_eq!(d_input.shape(), &[2, 3]);
    assert_eq!(d_input.data(), &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
  }

  #[test]
  fn add_backward_copies_gradient_to_both_inputs() {
    // Forward:   y = a + b
    //
    //   a = [[1, 2],             b = [[10, 20],
    //        [3, 4]]                   [30, 40]]
    //
    //   y = [[11, 22],
    //        [33, 44]]                 (unused — add_backward doesn't need a or b)
    //
    // Upstream gradient (pretend some loss produced this):
    //
    //   dL/dy = [[0.5, 1.0],
    //            [1.5, 2.0]]
    //
    // Local derivative is 1 everywhere, so by the chain rule
    // dL/da and dL/db are both just dL/dy copied unchanged.
    let d_output = Tensor::new(vec![0.5, 1.0, 1.5, 2.0], vec![2, 2]);
    let (d_a, d_b) = Tensor::add_backward(&d_output);
    assert_eq!(d_a.shape(), &[2, 2]);
    assert_eq!(d_a.data(), &[0.5, 1.0, 1.5, 2.0]);
    assert_eq!(d_b.shape(), &[2, 2]);
    assert_eq!(d_b.data(), &[0.5, 1.0, 1.5, 2.0]);
  }

  #[test]
  fn matmul_backward_smallest_case() {
    // Forward:
    //   A = [[1, 2]]           shape [1, 2]
    //   B = [[3],
    //        [4]]               shape [2, 1]
    //   Y = A @ B = [[1*3 + 2*4]] = [[11]]   shape [1, 1]
    //
    // Suppose upstream gradient dL/dY = [[1.0]] (scalar, shape [1, 1]).
    //
    // dL/dA = dL/dY @ B^T
    //       = [[1.0]] @ [[3, 4]]
    //       = [[3, 4]]                       shape [1, 2]  ✓ matches A
    //
    // dL/dB = A^T @ dL/dY
    //       = [[1],
    //          [2]] @ [[1.0]]
    //       = [[1],
    //          [2]]                          shape [2, 1]  ✓ matches B
    let a = Tensor::new(vec![1.0, 2.0], vec![1, 2]);
    let b = Tensor::new(vec![3.0, 4.0], vec![2, 1]);
    let d_output = Tensor::new(vec![1.0], vec![1, 1]);
    let (d_a, d_b) = Tensor::matmul_backward(&a, &b, &d_output);
    assert_eq!(d_a.shape(), &[1, 2]);
    assert_eq!(d_a.data(), &[3.0, 4.0]);
    assert_eq!(d_b.shape(), &[2, 1]);
    assert_eq!(d_b.data(), &[1.0, 2.0]);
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

  /// `Tensor::randn` must (a) produce the requested shape, (b) draw
  /// from `N(0, std²)` — empirical mean ~0 and variance ~std² over
  /// many samples, and (c) actually use the rng (not return zeros).
  /// Tolerances are loose enough for a correct impl to pass easily
  /// but tight enough to catch a forgotten `* std`, a wrong shape,
  /// or a fill-with-zeros stub.
  #[test]
  fn randn_produces_requested_shape_and_distribution() {
    use crate::rng::Rng;
    let mut rng = Rng::new(99);
    let std = 0.5;
    let t = Tensor::randn(vec![100, 100], std, &mut rng);

    assert_eq!(t.shape(), &[100, 100]);
    let n = t.data().len() as f32;

    let mean: f32 = t.data().iter().sum::<f32>() / n;
    let variance: f32 = t.data().iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n;

    assert!(mean.abs() < 0.05, "expected mean ~0, got {mean}");
    let want_var = std * std;
    assert!(
      (variance - want_var).abs() < 0.05,
      "expected variance ~{want_var}, got {variance}"
    );
  }
}
