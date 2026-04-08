use crate::embedding::Embedding;
use crate::layer_norm::LayerNorm;
use crate::tensor::Tensor;
use crate::transformer_block::TransformerBlock;

pub struct Gpt {
  // token embeddings, positional embeddings,
  pub token_emb: Embedding,
  pub pos_emb: Embedding,
  // transformer blocks, final layer norm,
  pub blocks: Vec<TransformerBlock>,
  // output projection weight matrix
  pub output_proj: Tensor,
  pub final_norm: LayerNorm,
}

impl Gpt {
  /// Create a new GPT model.
  ///
  /// - `vocab_size`: number of tokens in the vocabulary
  /// - `max_seq_len`: maximum sequence length (context window)
  /// - `d_model`: embedding dimension
  /// - `num_heads`: number of attention heads per block
  /// - `d_ff`: hidden dimension of the feed-forward network in each block
  /// - `num_layers`: number of transformer blocks
  pub fn new(
    vocab_size: usize,
    max_seq_len: usize,
    d_model: usize,
    num_heads: usize,
    d_ff: usize,
    num_layers: usize,
  ) -> Self {
    Gpt {
      token_emb: Embedding::new(vocab_size, d_model),
      pos_emb: Embedding::new(max_seq_len, d_model),
      blocks: (0..num_layers)
        .map(|_| TransformerBlock::new(d_model, num_heads, d_ff))
        .collect(),
      output_proj: Tensor::zeros(vec![d_model, vocab_size]),
      final_norm: LayerNorm::new(d_model),
    }
  }

  /// Forward pass through the full GPT model.
  ///
  /// Takes a slice of token IDs, returns logits of shape [seq_len, vocab_size].
  pub fn forward(&self, token_ids: &[usize]) -> Tensor {
    let seq_len = token_ids.len();
    let d_model = self.output_proj.dim(0);

    // 1. Look up token embeddings → [seq_len, d_model]
    let token_embeddings = self.token_emb.forward(token_ids);

    // 2. Look up positional embeddings for positions 0..seq_len → [seq_len, d_model]
    let positions: Vec<usize> = (0..seq_len).collect();
    let positional_embeddings = self.pos_emb.forward(&positions);

    // 3. Add them together → [seq_len, d_model]
    let mut x = token_embeddings.add(&positional_embeddings);

    // `x` is the "hidden state" that gets transformed as it passes thru
    // all the layers of the model, before being projected into logits

    //  4. Pass through each transformer block in sequence
    for block in &self.blocks {
      x = block.forward(&x);
    }

    // in this GPT-2 style architecture, normalization is run at the
    // beginning of each block, so we need one more cleanup norm pass
    // after all are done, so that the logits aren't too sensitive to
    // the raw magnitudes coming out of the final layer
    let normalized = self.final_norm.forward(&x);

    // "logits" are raw, un-normalized (by softmax) scores that come
    // out of the model's final layer. it actually returns "predictions",
    // or scores, for every input token position, because in training
    // the model predicts everything simultaneously. during inference,
    // all the rows except the last one (the new, generated token) are discarded
    let logits = normalized.matmul(&self.output_proj);
    logits
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn gpt_new_creates_model_with_correct_structure() {
    // tiny model: vocab=10, context=8, d_model=4, 1 head, d_ff=8, 2 layers
    let model = Gpt::new(10, 8, 4, 1, 8, 2);

    // Check token embedding dimensions
    assert_eq!(model.token_emb.num_entries(), 10);
    assert_eq!(model.token_emb.embed_dim(), 4);

    // Check positional embedding dimensions
    assert_eq!(model.pos_emb.num_entries(), 8);
    assert_eq!(model.pos_emb.embed_dim(), 4);

    // Check number of transformer blocks
    assert_eq!(model.blocks.len(), 2);

    // Check output projection shape: [d_model, vocab_size]
    assert_eq!(model.output_proj.shape(), &[4, 10]);
  }

  #[test]
  fn gpt_forward_produces_correct_output_shape() {
    // vocab=10, context=8, d_model=4, 1 head, d_ff=8, 2 layers
    let model = Gpt::new(10, 8, 4, 1, 8, 2);
    let logits = model.forward(&[3, 1, 7]);
    // 3 input tokens → logits for each position over the full vocabulary
    assert_eq!(logits.shape(), &[3, 10]);
  }

  #[test]
  fn gpt_forward_with_known_weights() {
    // Tiny model: vocab=3, context=4, d_model=2, 1 head, d_ff=2, 0 layers
    // Zero layers means: embed → add positions → final norm → project
    // With all-zero weights in attention/ffn, this lets us trace the math exactly.
    let mut model = Gpt::new(3, 4, 2, 1, 2, 0);

    // Set token embeddings
    model.token_emb.set_weight(0, &[1.0, 0.0]);
    model.token_emb.set_weight(1, &[0.0, 2.0]);

    // Set positional embeddings
    model.pos_emb.set_weight(0, &[0.1, 0.1]);
    model.pos_emb.set_weight(1, &[0.2, 0.2]);

    // After add: token + pos
    //   position 0, token 1: [0.0+0.1, 2.0+0.1] = [0.1, 2.1]
    //   position 1, token 0: [1.0+0.2, 0.0+0.2] = [1.2, 0.2]
    //
    // After layer norm (each row normalized to mean=0, var=1):
    //   [0.1, 2.1] → mean=1.1, std=1.0 → [-1.0, 1.0]
    //   [1.2, 0.2] → mean=0.7, std=0.5 → [1.0, -1.0]
    //
    // Output projection is zeros → logits are all zeros
    let logits = model.forward(&[1, 0]);
    assert_eq!(logits.shape(), &[2, 3]);
    for val in logits.data().iter() {
      assert!(val.abs() < 1e-5, "expected ~0, got {}", val);
    }
  }

  #[test]
  fn gpt_forward_with_nonzero_projection() {
    // vocab=2, context=4, d_model=2, 1 head, d_ff=2, 0 layers
    let mut model = Gpt::new(2, 4, 2, 1, 2, 0);

    model.token_emb.set_weight(0, &[1.0, 3.0]);
    model.pos_emb.set_weight(0, &[0.0, 0.0]);

    // After add: [1.0, 3.0]
    // After layer norm: mean=2.0, std=1.0 → [-1.0, 1.0]
    //   (layer norm gamma=1, beta=0 by default)
    //
    // Set output projection [d_model=2, vocab=2] to known values:
    //   [[1.0, 0.5],
    //    [0.5, 1.0]]
    // logits = [-1.0, 1.0] × [[1.0, 0.5], [0.5, 1.0]]
    //        = [-1.0*1.0 + 1.0*0.5, -1.0*0.5 + 1.0*1.0]
    //        = [-0.5, 0.5]
    model.output_proj = Tensor::new(vec![1.0, 0.5, 0.5, 1.0], vec![2, 2]);

    let logits = model.forward(&[0]);
    assert_eq!(logits.shape(), &[1, 2]);
    let data = logits.data();
    assert!((data[0] - -0.5).abs() < 1e-4, "got {}", data[0]);
    assert!((data[1] - 0.5).abs() < 1e-4, "got {}", data[1]);
  }
}
