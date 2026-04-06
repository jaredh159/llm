use crate::attention::MultiHeadAttention;
use crate::ffn::FeedForward;
use crate::layer_norm::LayerNorm;
use crate::tensor::Tensor;

pub struct TransformerBlock {
  pub ff: FeedForward,
  pub self_attn: MultiHeadAttention,
  pub norm1: LayerNorm,
  pub norm2: LayerNorm,
}

impl TransformerBlock {
  /// Create a new transformer block.
  /// `d_model`: embedding dimension
  /// `num_heads`: number of attention heads
  /// `d_ff`: hidden dimension of the feed-forward network
  pub fn new(d_model: usize, num_heads: usize, d_ff: usize) -> Self {
    TransformerBlock {
      ff: FeedForward::new(d_model, d_ff),
      self_attn: MultiHeadAttention::new(d_model, num_heads),
      norm1: LayerNorm::new(d_model),
      norm2: LayerNorm::new(d_model),
    }
  }

  /// Forward pass through the transformer block.
  /// Input shape: [seq_len, d_model]. Returns same shape.
  ///
  /// Pre-norm architecture (GPT-2 style):
  ///   x = x + attention(layer_norm_1(x))
  ///   x = x + ffn(layer_norm_2(x))
  pub fn forward(&self, input: &Tensor) -> Tensor {
    // NB: in both layers adding x is "residual connection"
    // prevents gradients from vanishing or exploding in deep networks
    // a layer can learn to output zeros if it has nothing useful to contribute
    // thus making it a passthru of the input

    // sub-layer 1: multi-head self-attention
    let mut x = input.add(&self.self_attn.forward(&self.norm1.forward(&input)));
    // sub-layer 2: feed forward
    x = x.add(&self.ff.forward(&self.norm2.forward(&x)));
    x
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn transformer_block_new_creates_valid_block() {
    // d_model=8, 2 heads, d_ff=32
    let block = TransformerBlock::new(8, 2, 32);
    // Forward pass with zeros should work and return correct shape.
    let input = Tensor::zeros(vec![3, 8]); // 3 tokens, d_model=8
    let output = block.forward(&input);
    assert_eq!(output.shape(), &[3, 8]);
  }

  #[test]
  fn transformer_block_residual_connections_add_input_back() {
    // d_model=2, 1 head, d_ff=2, 1 token
    // With all zero weights, both sub-layers produce zeros.
    // So the residual connections should preserve the input exactly:
    //   x + attention(ln1(x)) = x + 0 = x
    //   x + ffn(ln2(x))      = x + 0 = x
    let block = TransformerBlock::new(2, 1, 2);
    let input = Tensor::new(vec![3.0, 7.0], vec![1, 2]);
    let output = block.forward(&input);
    assert_eq!(output.shape(), &[1, 2]);
    // If residual connections are wired correctly, input passes through.
    // If they're missing, we'd get zeros (or something else entirely).
    let data = output.data();
    assert!((data[0] - 3.0).abs() < 1e-4, "got {}", data[0]);
    assert!((data[1] - 7.0).abs() < 1e-4, "got {}", data[1]);
  }
}
