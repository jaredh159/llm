use crate::tensor::Tensor;

pub struct Embedding {
  weight: Tensor,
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

  /// Forward pass: look up embeddings for a sequence of IDs.
  /// Returns a tensor of shape [seq_len, embed_dim].
  pub fn forward(&self, token_ids: &[usize]) -> Tensor {
    let mut output = Tensor::zeros(vec![token_ids.len(), self.embed_dim()]);
    for (tok_idx, id) in token_ids.iter().enumerate() {
      for dim_idx in 0..self.embed_dim() {
        let val = self.weight.get(&[*id, dim_idx]);
        output.set(&[tok_idx, dim_idx], val);
      }
    }
    output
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

  #[test]
  fn forward_sequence_of_tokens() {
    let mut emb = Embedding::new(4, 3);
    emb.set_weight(0, &[1.0, 2.0, 3.0]);
    emb.set_weight(2, &[4.0, 5.0, 6.0]);
    emb.set_weight(3, &[7.0, 8.0, 9.0]);

    let output = emb.forward(&[2, 0, 3]);
    assert_eq!(output.shape(), &[3, 3]); // [seq_len, embed_dim]
    // row 0 = embedding for token 2
    assert_eq!(
      output.data(),
      &[4.0, 5.0, 6.0, 1.0, 2.0, 3.0, 7.0, 8.0, 9.0]
    );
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

    let tok_out = tok_emb.forward(&token_ids);
    let pos_out = pos_emb.forward(&positions);

    // combine: token embedding + positional embedding
    let combined = tok_out.add(&pos_out);
    assert_eq!(combined.shape(), &[3, 3]);
    assert_eq!(
      combined.data(),
      &[4.1, 5.1, 6.1, 1.2, 2.2, 3.2, 4.3, 5.3, 6.3]
    );
  }
}
