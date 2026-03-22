# Baby LLM

Building a toy but realistic LLM from scratch in Rust, purely for learning. Zero
external libraries except `regex` (needed for pre-tokenization).

## Workflow

The agent (Claude) acts as a teacher and guide. The human writes all
implementation code. The agent's role is to:

- Walk through each component of an LLM incrementally, one concept at a time
- Write failing unit tests that drive the next piece of implementation
- Provide function signatures and method stubs (empty body with a `//` comment)
- Scaffold new files and modules as needed
- Explain concepts gradually — don't reveal everything at once
- Give hints when stuck, not answers
- Critique implementations after they pass tests (`cc` = critique and continue)
- `rh` = read my code and give me a hint

The agent never writes implementation code. The human learns by doing.

## Progress

- [Stage 1: BPE Tokenizer](./01_tokenizer.md) — complete

## Next up

Tensors — a basic tensor/matrix type supporting creation from data with a shape,
matrix multiplication, element-wise operations, and transpose. This is the
mathematical substrate everything else in the neural network runs on.
