# Stage 7: Transformer Block

Wires together the components from stages 4-6 (layer normalization, multi-head
self-attention, feed-forward network) into the core repeating unit of a transformer.

## Concepts

- **Pre-norm architecture** (GPT-2 style): layer norm is applied *before* each
  sub-layer, not after. Formula:
  ```
  x = x + attention(norm1(x))
  x = x + ffn(norm2(x))
  ```

- **Residual connections**: the `x +` wrapping each sub-layer. Not a separate module —
  just tensor addition. Borrowed from ResNet (2015, He et al.) where it solved vanishing
  gradients in deep image networks. Each layer gets a "do no harm" default: if it has
  nothing useful to contribute, it can learn to output zeros and the input passes through.

- **Sub-layers**: standard term for the two steps inside a transformer block.
  Sub-layer 1 is attention, sub-layer 2 is feed-forward.

## Key decisions

- Fields made `pub` on `TransformerBlock`, `MultiHeadAttention`, and `FeedForward` to
  allow cross-module testing with controlled weights.
- Standard naming: `self_attn`, `norm1`/`norm2`, `ff`.

## Files

- `src/transformer_block.rs` — `TransformerBlock` struct with `new` and `forward`
- `src/attention.rs` — fields made pub
- `src/ffn.rs` — fields made pub
