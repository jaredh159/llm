use crate::tensor::Tensor;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Embedding {
  pub weight: Tensor,
}

/// Activations stashed by `forward` for `backward` to consume.
///
/// Embedding is a special case in the activation-caching story: `forward`
/// is a pure index lookup (no intermediate computation worth caching) and
/// `backward` has no recompute — it just scatters `d_output` rows into
/// `d_weight` using `token_ids`. So this cache exists for **API uniformity**:
/// every component returns a `*Cache` from `forward` so the higher levels
/// can plumb caches without per-component branching.
///
/// What goes here? The one thing `backward` needs that the cache can
/// provide instead of having it passed as a separate parameter — the
/// token IDs that were looked up. Same type as the slice `forward`
/// receives, but owned (cached for later use).
pub struct EmbeddingCache {
  token_ids: Vec<usize>,
}

impl Embedding {
  /// Create an embedding table with `num_entries` rows of `embed_dim` dimensions.
  pub fn new(num_entries: usize, embed_dim: usize) -> Self {
    Embedding {
      // TODO: randomize weights
      weight: Tensor::zeros(vec![num_entries, embed_dim]),
    }
  }

  /// Returns the number of entries (rows) in the embedding table.
  pub fn num_entries(&self) -> usize {
    self.weight.shape()[0]
  }

  /// Returns the dimensionality of each embedding vector.
  pub fn embed_dim(&self) -> usize {
    self.weight.shape()[1]
  }

  /// Manually set the embedding vector for a given entry.
  pub fn set_weight(&mut self, entry_id: usize, values: &[f32]) {
    assert!(values.len() == self.embed_dim());
    for i in 0..self.embed_dim() {
      self.weight.set(&[entry_id, i], values[i]);
    }
  }

  /// Look up the embedding vector for a single entry by ID.
  pub fn lookup(&self, token_id: usize) -> Tensor {
    self.weight.row(token_id)
  }

  /// Returns a reference to the underlying weight tensor.
  pub fn weight(&self) -> &Tensor {
    &self.weight
  }

  /// Gradient of `Embedding::forward` with respect to the embedding weight
  /// table.
  ///
  /// Forward was a pure index lookup: `output[i] = weight[token_ids[i]]`.
  /// There's no `d_input` — token IDs are discrete integers, not
  /// differentiable.
  ///
  /// The gradient for the weight table is: for each position `i` in the
  /// sequence, scatter `d_output[i]` (the upstream gradient for that
  /// position) into row `token_ids[i]` of `d_weight`. If the same token
  /// ID appears at multiple positions, those contributions **accumulate**
  /// (add together) — same sum-over-uses rule as broadcasting in
  /// `add_bias_backward`.
  ///
  /// - `token_ids`: the same IDs used in the forward pass.
  /// - `d_output`:  upstream gradient, shape `[seq_len, embed_dim]`.
  ///
  /// Returns `d_weight` with the same shape as the embedding table
  /// `[num_entries, embed_dim]`.
  ///
  /// `_cache` is the `EmbeddingCache` returned by the matching `forward` —
  /// threaded through here for the signature but **not yet read** (the
  /// `token_ids` parameter still wins). The next increment swaps backward
  /// to read `cache.token_ids` instead and renames this to `cache`.
  pub fn backward(&self, token_ids: &[usize], d_output: &Tensor, cache: &EmbeddingCache) -> Tensor {
    let mut d_weight = Tensor::zeros(self.weight.shape.clone());
    for (tok_idx, token_id) in cache.token_ids.iter().enumerate() {
      let row = d_output.row(tok_idx);
      for (dim_idx, val) in row.data.iter().enumerate() {
        d_weight.data[token_id * self.embed_dim() + dim_idx] += val
      }
    }
    d_weight
  }

  /// Forward pass: look up embeddings for a sequence of IDs.
  /// Returns the output tensor (shape `[seq_len, embed_dim]`) and an
  /// `EmbeddingCache` of intermediates that `backward` will consume —
  /// see `EmbeddingCache`'s doc comment.
  ///
  /// The math here is unchanged. Build the cache from `token_ids` so
  /// backward can read the IDs from there instead of a separate parameter.
  pub fn forward(&self, token_ids: &[usize]) -> (Tensor, EmbeddingCache) {
    let mut output = Tensor::zeros(vec![token_ids.len(), self.embed_dim()]);
    for (tok_idx, id) in token_ids.iter().enumerate() {
      for dim_idx in 0..self.embed_dim() {
        let val = self.weight.get(&[*id, dim_idx]);
        output.set(&[tok_idx, dim_idx], val);
      }
    }
    (output, EmbeddingCache { token_ids: token_ids.into() })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn create_embedding_table() {
    let emb = Embedding::new(100, 32);
    assert_eq!(emb.num_entries(), 100);
    assert_eq!(emb.embed_dim(), 32);
  }

  #[test]
  fn lookup_single_token() {
    let mut emb = Embedding::new(4, 3);
    // manually set row 2 to known values
    emb.set_weight(2, &[0.5, 1.0, 1.5]);
    let vec = emb.lookup(2);
    assert_eq!(vec.shape(), &[3]);
    assert_eq!(vec.data(), &[0.5, 1.0, 1.5]);
  }

  /// First step of Embedding activation caching. Embedding has no recompute
  /// in `backward`, so this cache exists for API uniformity — every component
  /// returns a `*Cache` from `forward`. The one piece worth caching is the
  /// `token_ids` themselves, so backward can read them from the cache instead
  /// of taking a separate parameter (next test drives that swap).
  #[test]
  fn forward_returns_cache_with_token_ids() {
    let mut emb = Embedding::new(4, 3);
    emb.set_weight(0, &[1.0, 2.0, 3.0]);
    emb.set_weight(2, &[4.0, 5.0, 6.0]);

    let token_ids = vec![2, 0, 2];
    let (_output, cache) = emb.forward(&token_ids);

    // Cache holds an owned copy of the token IDs that were looked up.
    assert_eq!(cache.token_ids, vec![2, 0, 2]);
  }

  #[test]
  fn forward_sequence_of_tokens() {
    let mut emb = Embedding::new(4, 3);
    emb.set_weight(0, &[1.0, 2.0, 3.0]);
    emb.set_weight(2, &[4.0, 5.0, 6.0]);
    emb.set_weight(3, &[7.0, 8.0, 9.0]);

    let (output, _) = emb.forward(&[2, 0, 3]);
    assert_eq!(output.shape(), &[3, 3]); // [seq_len, embed_dim]
    // row 0 = embedding for token 2
    assert_eq!(
      output.data(),
      &[4.0, 5.0, 6.0, 1.0, 2.0, 3.0, 7.0, 8.0, 9.0]
    );
  }

  /// Drives the second half of Embedding caching: `backward` should read
  /// `cache.token_ids` instead of the `token_ids` parameter.
  ///
  /// There's no recompute to delete here (unlike LayerNorm/FFN), so the
  /// swap is a one-line change inside the loop — but the test still has
  /// to *prove* it happened. Same trick as before: build a cache from
  /// `real_token_ids`, then call `backward` with a *different* set of
  /// `token_ids` as the parameter. If backward reads the cache,
  /// `d_weight` scatters into rows for `real_token_ids`; if it reads the
  /// param, it scatters into rows for `bogus_token_ids` (visibly wrong).
  ///
  /// We pick bogus IDs that hit completely different rows (1 and 3, vs.
  /// real's 0 and 2) so a regression is loud in the assertion output.
  ///
  /// (After the swap, the `token_ids` parameter becomes truly dead inside
  /// `backward`. Same "drop input from backward signature" cleanup deferred
  /// to the wider pass — for now keep the parameter, just stop reading it.)
  #[test]
  fn backward_reads_token_ids_from_cache_not_param() {
    let emb = Embedding::new(4, 3);

    let real_token_ids = vec![2, 0, 2];
    // same length, but every ID is different — would scatter into rows
    // {1, 3} instead of {0, 2} if backward used the param.
    let bogus_token_ids = vec![1, 3, 1];

    let d_output = Tensor::new(
      vec![
        0.1, 0.2, 0.3, //
        0.4, 0.5, 0.6, //
        0.7, 0.8, 0.9,
      ],
      vec![3, 3],
    );

    let (_, cache) = emb.forward(&real_token_ids);

    // Reference: matched param + cache.
    let ref_d_weight = emb.backward(&real_token_ids, &d_output, &cache);

    // Mismatched: cache from real_token_ids, but `token_ids` param is bogus.
    let actual_d_weight = emb.backward(&bogus_token_ids, &d_output, &cache);

    assert_eq!(actual_d_weight.shape(), ref_d_weight.shape());
    for (i, (a, e)) in actual_d_weight
      .data()
      .iter()
      .zip(ref_d_weight.data())
      .enumerate()
    {
      assert!(
        (a - e).abs() < 1e-5,
        "d_weight[{i}]: actual={a}, expected={e} — backward must read cache.token_ids"
      );
    }
  }

  #[test]
  fn embedding_backward_scatters_gradient_into_used_rows() {
    // 4 entries, embed_dim=3. Sequence uses tokens [2, 0, 2].
    // Token 2 appears twice → its gradient should be the SUM of
    // d_output rows 0 and 2.
    let mut emb = Embedding::new(4, 3);
    emb.set_weight(0, &[1.0, 2.0, 3.0]);
    emb.set_weight(2, &[4.0, 5.0, 6.0]);

    let token_ids = vec![2, 0, 2];
    // upstream gradient, shape [3, 3] (seq_len=3, embed_dim=3)
    let d_output = Tensor::new(
      vec![
        0.1, 0.2, 0.3, // position 0 → token 2
        0.4, 0.5, 0.6, // position 1 → token 0
        0.7, 0.8, 0.9, // position 2 → token 2
      ],
      vec![3, 3],
    );

    let (_, cache) = emb.forward(&token_ids);
    let d_weight = emb.backward(&token_ids, &d_output, &cache);

    // d_weight should have shape [4, 3] (same as weight table).
    assert_eq!(d_weight.shape(), &[4, 3]);

    // Row 0 (token 0, used once at position 1):
    //   [0.4, 0.5, 0.6]
    assert_eq!(d_weight.get(&[0, 0]), 0.4);
    assert_eq!(d_weight.get(&[0, 1]), 0.5);
    assert_eq!(d_weight.get(&[0, 2]), 0.6);

    // Row 1 (token 1, never used): all zeros
    assert_eq!(d_weight.get(&[1, 0]), 0.0);
    assert_eq!(d_weight.get(&[1, 1]), 0.0);
    assert_eq!(d_weight.get(&[1, 2]), 0.0);

    // Row 2 (token 2, used at positions 0 and 2 — gradients accumulate):
    //   [0.1+0.7, 0.2+0.8, 0.3+0.9] = [0.8, 1.0, 1.2]
    assert!((d_weight.get(&[2, 0]) - 0.8).abs() < 1e-5);
    assert!((d_weight.get(&[2, 1]) - 1.0).abs() < 1e-5);
    assert!((d_weight.get(&[2, 2]) - 1.2).abs() < 1e-5);

    // Row 3 (token 3, never used): all zeros
    assert_eq!(d_weight.get(&[3, 0]), 0.0);
    assert_eq!(d_weight.get(&[3, 1]), 0.0);
    assert_eq!(d_weight.get(&[3, 2]), 0.0);
  }

  #[test]
  fn token_plus_positional_embeddings() {
    // token embedding: 4 tokens, 3 dims
    let mut tok_emb = Embedding::new(4, 3);
    tok_emb.set_weight(0, &[1.0, 2.0, 3.0]);
    tok_emb.set_weight(2, &[4.0, 5.0, 6.0]);

    // positional embedding: 3 positions, 3 dims (same embed_dim!)
    let mut pos_emb = Embedding::new(3, 3);
    pos_emb.set_weight(0, &[0.1, 0.1, 0.1]);
    pos_emb.set_weight(1, &[0.2, 0.2, 0.2]);
    pos_emb.set_weight(2, &[0.3, 0.3, 0.3]);

    let token_ids: Vec<usize> = vec![2, 0, 2];
    let positions: Vec<usize> = (0..token_ids.len()).collect();

    let (tok_out, _) = tok_emb.forward(&token_ids);
    let (pos_out, _) = pos_emb.forward(&positions);

    // combine: token embedding + positional embedding
    let combined = tok_out.add(&pos_out);
    assert_eq!(combined.shape(), &[3, 3]);
    assert_eq!(
      combined.data(),
      &[4.1, 5.1, 6.1, 1.2, 2.2, 3.2, 4.3, 5.3, 6.3]
    );
  }
}
