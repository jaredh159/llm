# Stage 2: Tensors

## What we built

A basic tensor type in Rust — the mathematical substrate that everything in the
neural network runs on. The tensor lives in `src/tensor.rs` and consists of:

- **Tensor struct** — holds a flat `Vec<f32>` of data, a `Vec<usize>` shape
  describing the dimensions, and a precomputed `Vec<usize>` of strides for
  efficient index computation
- **new(), zeros(), ones()** — constructors. `new()` validates that data length
  matches the product of the shape dimensions
- **get(), set()** — element access by multi-dimensional coordinates, converted
  to a flat index via strides
- **row()** — extract a row from a 2D tensor as a 1D tensor (needed for
  embedding lookups)
- **add(), sub(), mul()** — element-wise binary operations via a shared
  `elem_wise_op()` helper that takes a closure
- **scale()** — multiply every element by a scalar
- **transpose()** — swap rows and columns of a 2D tensor
- **matmul()** — matrix multiplication using the classic three-loop algorithm

## Build order

We built it incrementally, test-first, one failing test at a time:

1. **Struct and new()** — decided on fields (`data`, `shape`), implemented
   `new()` with `shape()` and `data()` accessors. Discussed what "shape" means
   conceptually before writing any code.

2. **Shape validation** — added `assert!` in `new()` that
   `data.len() == shape.iter().product()`. Scalar tensors (empty shape) work
   because the product of an empty iterator is 1.

3. **zeros() and ones()** — convenience constructors that delegate to `new()`.
   Implemented both in one step since the pattern was obvious after `zeros()`.

4. **get()** — element access by multi-dimensional coordinates. Required
   understanding strides: the stride for dimension `i` is the product of
   `shape[i+1..]`. The last dimension's stride is always 1 (product of empty
   slice). Initially computed strides on every `get()` call.

5. **set()** — write side of `get()`. Extracted shared `index()` helper to avoid
   duplicating the stride/index computation.

6. **Element-wise add** — first version used clone + indexed mutation. Refactored
   to use `iter().zip().map()` which is more idiomatic Rust. Then extracted
   `elem_wise_op()` with a closure parameter so sub/mul became one-liners.

7. **sub() and mul()** — trivial after `elem_wise_op()` extraction.

8. **scale()** — scalar multiplication, single `iter().map().collect()`.

9. **transpose()** — swap rows and columns. Iterate over the output shape, read
   from swapped coordinates in the input. Initially had the loop variable order
   wrong (iterating input positions instead of output positions).

10. **matmul()** — the big one. Required extensive conceptual discussion first
    (dot products, row-times-column, M/K/N dimensions). Worked a 3x2 × 2x3
    problem on paper before coding. Three nested loops: M (rows of output),
    N (cols of output), K (dot product accumulation). Uses zero-initialized
    output with `+=` accumulation.

11. **row()** — extract a row from a 2D tensor by slicing the flat data directly,
    leveraging row-major storage.

12. **Strides optimization** — precomputed strides at construction time and
    stored on the struct, so `index()` does a simple multiply-and-sum instead of
    recomputing `product()` on every access.

## Struggles and lessons

- **Five failing tests at once** — the initial scaffolding had all constructor
  tests uncommented simultaneously. Switched to one-at-a-time to keep a single
  clear target. This became a workflow rule going forward.

- **Transpose loop order** — first attempt iterated over the *input* shape's
  dimensions and used swapped indices for reading, but the logic was confused.
  The fix: iterate over the *output* shape and read from swapped positions in the
  input. Thinking in terms of "where does each output element come from?" is
  clearer than "where does each input element go?"

- **Transpose broke after strides optimization** — `transpose()` was originally
  constructing the Tensor struct directly with `Vec::with_capacity()`. After
  routing everything through `new()` (which validates data length), an empty vec
  with only capacity failed the assertion. Fixed by using `Tensor::zeros()` and
  `set()` instead.

- **Matmul loop structure** — first attempt only had two loops (M and K),
  missing the N loop over output columns. Second attempt had the middle loop
  iterating over the wrong dimension (`self.shape[1]` instead of
  `other.shape[1]`). Third attempt had confused indexing (adding loop variables
  together instead of using them independently). The key insight: the outer two
  loops address the output cell `[m, n]`, and the inner loop accumulates the dot
  product along K with `self.get(&[m, k]) * other.get(&[k, n])`.

## Discussions

- **What is a tensor?** — a generalization of scalars (0D), vectors (1D), and
  matrices (2D) to arbitrary dimensions. The term comes from Latin *tensus*
  ("stretched"), coined by Woldemar Voigt in 1898 for crystal stress analysis,
  formalized by Ricci-Curbastro and Levi-Civita ~1900, made famous by Einstein
  for general relativity. In ML the meaning is looser — just "n-dimensional
  array with a shape." Popularized in ML by TensorFlow (2015).

- **Why not nested vecs?** — a flat `Vec<f32>` plus shape metadata is
  cache-friendly (contiguous memory), makes reshaping free (just change the
  shape), and makes the math cleaner via strides.

- **Why f32 everywhere?** — f32 was the standard for years. f16 and bf16 are now
  common (bf16 especially for training — same exponent range as f32 with less
  mantissa precision). int8/int4 used for quantization (compressing trained
  models for cheaper inference). For learning purposes, f32 everywhere avoids
  generic trait-bound noise without sacrificing any conceptual understanding.

- **What are tensors used for in LLMs?** — everything. Token embeddings
  (`[seq_len, embed_dim]`), attention scores (`[num_heads, seq_len, seq_len]`),
  weight matrices (`[embed_dim, embed_dim]`), feed-forward layers, layer outputs.
  "7 billion parameters" = 7 billion f32 values across all weight tensors.

- **Shape terminology** — "shape" is universal (PyTorch, TensorFlow, NumPy, JAX
  all use it). Related: "rank"/"ndim" = number of dimensions, "axis" = a specific
  position in the shape, "size"/"numel" = total element count.

- **4D+ tensors** — 4D comes up naturally: batch of images
  `[batch, channels, H, W]`, multi-head attention scores
  `[batch, heads, seq, seq]`. 5D+ is rare.

- **Dot product vs matmul** — dot product is two vectors → one scalar
  (pair-multiply-sum). Matmul is two matrices → one matrix, where each output
  cell is a dot product of a row from A with a column from B. Rows × columns
  (not rows × rows) because each output element needs to be a weighted
  combination of *all* inputs — that's the mixing that makes neural networks
  work.

- **M, N, K** — standard letters for matmul dimensions, used everywhere from
  textbooks to NVIDIA's cuBLAS docs. `[M, K] × [K, N] → [M, N]`. K is the
  shared "zipper" dimension that gets summed over.

- **Is the three-loop matmul the "right" algorithm?** — yes, it's the textbook
  approach. O(M×N×K) and unavoidable for naive implementations. Production speed
  comes from hardware optimization (cache access patterns, SIMD, GPU
  parallelism), not algorithmic cleverness. The logical structure is the same.

## File structure

```
src/
  lib.rs          — crate root, exports tokenizer and tensor modules
  main.rs         — placeholder main binary
  tokenizer.rs    — the BPE tokenizer (stage 1)
  tensor.rs       — the tensor type and 14 unit tests
  bin/
    bpe_playground.rs — CLI playground for the tokenizer
```
