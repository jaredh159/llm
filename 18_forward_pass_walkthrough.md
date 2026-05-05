# Stage 18: Forward Pass Walkthrough (Conceptual)

## What we did

No code. A guided conceptual pass through the inference forward path,
end-to-end from token IDs in toward (almost) logits out, with the agent
fielding "is this the right intuition?" and "what's the right way to
think about X?" questions at each step. Goal was to firm up the mental
model before resuming implementation work, and to surface any places
where the working intuition was vague or wrong.

Stopped roughly at the end of the FFN inside a transformer block.
Hasn't yet covered: the trailing layer norm at the end of the stack,
the unembedding projection, the softmax over vocab, sampling. Those
are the natural pickup points for a follow-up walkthrough.

## Topics covered, in order

1. **Token embeddings** — lookup-table mechanics, what gets learned,
   the "in isolation" framing.
2. **Vectors vs points** — geometric mental model, magnitude, dot
   product, cosine similarity, `|x|` notation.
3. **Init scheme** — Gaussian (`N(0, 0.02)`), bell-curve = normal =
   Gaussian, why small std matters.
4. **Positional embeddings** — same lookup mechanism, input-independent
   output, why a vector and not a scalar.
5. **Empirical analysis of learned positional embeddings** — what
   people see when running PCA/SVD on the table; brief detour to define
   Fourier / PCA / SVD.
6. **Token + positional embedding addition** — why addition is sane;
   the "gradient descent learns to put them in separable subspaces"
   property.
7. **RoPE** — modern frontier alternative; pure math, no learned
   parameters, applied to Q/K inside attention rather than added to the
   residual stream.
8. **Context length bottlenecks** — O(T²) attention as the dominant
   constraint; KV cache; weights are length-conditioned by training
   distribution; FlashAttention, sparse/sliding attention, RoPE
   scaling, state-space models (Mamba) as the active research fronts.
9. **Layer normalization** — per-token across `d_model`; gamma/beta as
   per-channel learned calibration applied uniformly across tokens; why
   the residual stream itself is never normalized (only copies that
   flow into sub-layers).
10. **RMSNorm** — LayerNorm minus the parts that didn't pull their
    weight; performance-motivated; standard at frontier scale today.
11. **Layer norm history** — Ba/Kiros/Hinton 2016; predates the
    Transformer paper.
12. **Multi-head attention** — heads as different *lenses* on every
    token, not different *windows* on the sequence; the slice happens
    along `d_model`, not along `T`.
13. **MoE** — slots into the FFN position; per-token routing through
    top-K experts; attention untouched.
14. **Q / K / V intuition** — soft dictionary lookup; each token
    publishes a question, a self-description, and a payload; Q·K
    matches asker to advertiser, softmax weights, weighted sum of V's.
15. **Bahdanau / Luong attention history** — attention existed as an
    add-on to encoder-decoder RNNs from 2014–2017 before *Attention Is
    All You Need* dropped the RNN entirely.
16. **RNN limitations** — sequential processing kills GPU parallelism;
    vanishing/exploding gradients through recurrent multiplication;
    long-range dependencies degrade; one fixed-size hidden vector as
    the information bottleneck.
17. **Residual connection / residual stream** — the addition after each
    sub-layer; the "main bus" interpretability framing; gradient flow;
    default-identity behavior; why depth becomes safe.
18. **Residual stream magnitude grows monotonically** — confirmed real,
    not a bug; layer norms before sub-layers insulate them from caring
    about absolute scale.
19. **Second layer norm in the block** — same operation, separate
    learned parameters, prepares input for FFN.
20. **FFN** — per-token (no cross-token mixing); expand-`d_ffn`-then-
    contract pattern; activation as the nonlinearity that prevents the
    whole sandwich from collapsing into a single matrix; key-value
    memory framing as where most of the model's stored knowledge is
    thought to live.
21. **Linear vs nonlinear** — strict math meaning of "linear" (matrix
    multiplication); why two stacked linear layers without an
    activation collapse to one; universal approximation requires the
    nonlinearity.
22. **Biases** — what they encode (per-dimension baselines, ReLU firing
    thresholds); modern frontier models (Llama, etc.) often drop them;
    layer norm's `beta` already provides bias-like calibration.

## Mental model corrections

Things the user came in fuzzy on, and what got sharpened:

- **"Embedding = point in space"** → upgraded to "embedding = arrow
  (vector)." Same triple of numbers, but the vector reading is what
  makes the arithmetic the model actually performs (addition, dot
  products, matrix transformations) feel natural. Points let you
  visualize a single embedding; arrows let you reason about how
  embeddings interact.
- **"Initial values are randomized between -1 and 1"** → upgraded to
  "drawn from a Gaussian centered at 0 with small std (0.02)." The
  Gaussian has unbounded tails; what controls the spread is std, not a
  hard interval. ~99.7% of values fall within ±0.06 at init.
- **"Gamma and beta let the model override the normalization"** →
  sharpened to "gamma and beta are per-dimension learned calibrations
  applied *uniformly across all tokens*." They cannot restore per-token
  magnitude information (that is irrecoverably destroyed by the
  normalization step). They tune which channels are loud/quiet on
  average across all inputs.
- **"Multi-head attention slices the sequence into per-head chunks"**
  → corrected to "multi-head attention slices the `d_model` axis. Every
  head sees every token; what differs is the `d_head`-sized projection
  of each token that head is looking at." Heads = different lenses on
  the whole sequence, not different windows.
- **"Layer norm smooths or calms values to prevent
  vanishing/exploding"** → sharpened to "layer norm re-scales each
  token's vector to a known statistical shape (mean 0, variance 1) so
  downstream layers always see a consistent magnitude regardless of
  what the residual stream has accumulated upstream." The "calming"
  effect on training is a *consequence*, not the operation itself.
- **"Why not just use a scalar for position info?"** → resolved by
  three architectural facts: (a) there is only one input channel per
  token (a `d_model` vector); (b) causal LMs don't know total sequence
  length in advance; (c) attention's downstream consumer is a dot
  product over Q/K, where positional contributions need to live in a
  vector space to be useful.
- **"Adding token + positional embeddings should scramble both"** →
  resolved by the empirical observation that gradient descent allocates
  the two tables to occupy mostly separable subspaces of `d_model`,
  so downstream linear projections can decompose the sum into its
  parts. Not guaranteed by the math; learned because it's useful.

## Discussions

### Token embeddings and what "learned in isolation" means

The token embedding is keyed only by the token ID — same row regardless
of context, position, or surrounding tokens. So whatever the model
encoded into that row had to compress *every* observed use of the token
across the entire training corpus into one `d_model`-dimensional
vector. For polysemous tokens (`bank`, `bat`), that vector is a
superposition/average of all senses; disambiguation gets resolved later
by attention as context becomes available. The embedding is the
model's *prior* on what a token tends to mean; every transformer block
above it gradually un-isolates it.

### Why the dot product feels related to cosine similarity

Because it is. `a · b = |a| · |b| · cos(θ)`. Cosine similarity is just
the dot product with magnitudes divided out. So:

- **Dot product** = "alignment × magnitudes."
- **Cosine similarity** = "alignment alone."

For semantic comparison (are these embeddings about similar concepts?),
cosine — magnitude shouldn't bias the comparison. For attention scores,
raw dot products of Q and K — the magnitudes carry information the
model legitimately wants. (And it's why attention divides by
`√d_k` later: to control how those magnitudes scale as `d_k` grows.)

### Why a vector for position info, not a scalar

Three reasons in increasing fundamentality:

1. **No extra input channel exists.** The architecture has one input
   slot per token: a `d_model` vector. Position info has to live inside
   it. Adding a scalar to a vector is just broadcast — it shifts every
   dimension uniformly, which is useless.
2. **Causal LMs don't know total length.** At position 50, the model
   doesn't know if the sequence is 51 or 5000 tokens. So
   "position-and-length pair" isn't an available feature.
3. **Attention needs *relative* position, not absolute.** Attention
   computes Q·K. To make "I'm 4 positions behind you" a recoverable
   signal in that dot product, the positional contribution needs vector
   geometry. Sinusoidal encodings get this for free: `pos(N) · pos(M)`
   decomposes into terms depending only on `N − M`.

### Empirical structure of learned positional embeddings

When people PCA/SVD the learned positional embedding table from a
trained model (GPT-2 is the canonical case because weights are public),
they consistently find:

- A strong diagonal band in the cosine-similarity-between-positions
  heatmap. Adjacent positions are highly similar; similarity falls off
  smoothly with distance. The smoothness intuition is real.
- Top principal components, plotted against position index, look like
  sine waves at progressively higher frequencies. The model
  rediscovers something Fourier-like on its own, even though there's no
  architectural pressure for it. This is part of why hand-designed
  sinusoidal encodings perform comparably to learned ones — the model
  effectively reinvents them.
- Tail rows (positions rarely seen during training) are visibly noisier
  — the smooth structure breaks down. This is the empirical observation
  behind "learned absolute positional embeddings extrapolate poorly,"
  which is part of why the field moved to RoPE/ALiBi.

### RoPE — what it is and why it took over

Used by most frontier-scale models (Llama, modern Claude, etc.). Key
properties:

- **Zero learned parameters.** Pure math; rotation angles defined by a
  fixed geometric-progression formula similar in spirit to sinusoidal
  encodings.
- **Applied inside attention, not on the residual stream.** Q and K
  vectors get rotated by an angle proportional to position before the
  Q·K matmul. V is untouched. The residual stream is untouched.
- **Q·K dot products end up depending only on relative offset
  `m − n`** by algebraic cancellation. So attention naturally encodes
  relative position.
- **Easier to extrapolate.** No "trained tail" problem on the
  positional side. (But the rest of the model's weights are still
  length-conditioned by training, so RoPE alone doesn't unlock
  arbitrary context — that requires combining it with RoPE-scaling
  tricks like YaRN and explicit long-context training.)

If we ever wanted to add RoPE to this codebase, the work is roughly:
implement the rotation forward/backward (similar in scope to layer
norm), delete the positional embedding module and the addition step,
and remove the positional embedding tensor from the parameter-tracking
sites. Probably a weekend afternoon, less complex than building
attention itself was. Would also be a natural forcing function for the
`GptGrads::iter_params()` refactor flagged in CLAUDE.md.

### What actually limits context length

RoPE removes the *learned-table* cap on positions, but the dominant
constraint is now:

- **Attention is O(T²)** in compute and memory. Doubling context
  quadruples attention cost.
- **KV cache scales linearly with T but with a fat constant.** At
  frontier scale, multi-million-token KV cache runs into hundreds of
  GB of memory.
- **Weights are length-conditioned.** Even with RoPE, the rest of the
  model has only been trained against the relative-offset distribution
  it saw during training. Run it past that range without scaling tricks
  + long-context fine-tuning, and quality collapses.

The actual long-context wins of recent years have come from stacking:
RoPE (or similar), FlashAttention (same algebraic O(T²) cost but
memory-efficient implementation), RoPE-scaling techniques (YaRN, NTK-
aware), and explicit long-context training runs. None alone gets you
there.

Active research directions split into "go longer" (state-space models
like Mamba, hybrid architectures like Jamba, sparse/sliding attention,
ring attention for distribution) and "use what we have better" (RAG,
agentic chunking, prefix caching, long-context-quality training). The
field is genuinely undecided which dominates.

### Layer normalization — what it really does

Per-token, across `d_model`, independently. Each row of the input gets
its own mean and std computed from its own components, then is
normalized to mean 0 / variance 1, then rescaled and shifted by learned
per-dimension `gamma` and `beta`. Everything in this operation is
intra-token; nothing crosses between positions.

The "magnitude reset" framing is more accurate than "smoothing." What
gets destroyed is per-token absolute magnitude information — gone after
this step, intentionally, because that's the drift that would otherwise
compound through deep stacks. What survives is the relative pattern
within each token's vector. Gamma and beta then introduce per-channel
calibration that's *uniform across all tokens* — they tune which
dimensions are loud/quiet on average, but cannot restore per-token
magnitude differences.

ASCII walkthrough done with a small `[3 tokens × 4 dims]` example
showing pre-norm values spanning very different scales (token 1 at ±10,
token 2 at 0.4–0.6) all coming out at the same statistical shape after
normalization, then a second pass showing how gamma/beta apply
identically per column.

### Multi-head attention — heads as lenses, not windows

Critical correction. The split into heads happens along the `d_model`
axis, not the `T` axis. After the `WQ`/`WK`/`WV` matmuls produce
`[T, d_model]` tensors, those get reshaped to `[T, n_heads, d_head]`
where `d_head = d_model / n_heads`. Every head sees every token;
heads differ in *which* `d_head`-sized projection of each token they
see.

The implication: `n_heads` independent attention patterns get computed,
each from a different learned projection of the same input. Heads
naturally specialize during training — empirically you find heads that
attend to the previous token, heads that track coreference, heads that
do induction-style copy patterns, syntactic heads, etc. The
specialization is gradient-descent-discovered, not architecturally
mandated.

The slicing approach is also dramatically more parameter-efficient than
running `n_heads` separate full-`d_model` attention computations: total
parameters stay at `d_model²` per projection (one big `WQ`), but you
get `n_heads` parallel attention patterns out of it. Free additional
structure.

### Q / K / V — three roles per token

Each token simultaneously plays:

- **Query**: "what info do I need?" — the search request.
- **Key**: "what am I, in case anyone is searching?" — the
  self-description for matching.
- **Value**: "what would I deliver if matched?" — the actual content.

Soft Redis: Q gets dot-producted against every K, softmax produces
weights, output is the weighted sum of every V. Key separated from
value because how-to-be-found and what-to-deliver are usefully
different — a noun might advertise "I'm a singular person noun" but
deliver a rich representation of which specific person, in what role,
with what modifiers.

The self-referential bit (every token is simultaneously asker and one
of the responders) is what makes this initially confusing.

### The four-and-only-four learned matrices in attention

`WQ`, `WK`, `WV`, `WO` — each `d_model × d_model`. No biases (in
modern convention; original Transformer paper had them). No other
learned parameters in attention. Per-block parameter count for
attention is `4 × d_model²`.

This matters because it makes attention surprisingly parameter-light
relative to FFN — most of a transformer's parameter budget actually
lives in the FFN layers, not in attention.

### MoE — where it slots in

MoE replaces the FFN sub-layer specifically. Attention is untouched.
Each "expert" is itself a regular FFN; a small router scores `n_experts`
candidates per token; top-K (typically 2) get selected; their outputs
are weighted-summed by router score. **Per-token routing** — different
tokens in the same sequence go through different experts.

Trade: parameter count multiplies by ~`n_experts` (in memory) but
per-token compute stays roughly constant (only K experts active per
token). Mixtral 8x7B sits at ~47B total params / ~13B active per token.
DeepSeek-V3 pushes much harder (256 experts, top-8) for ~671B total /
~37B active.

### RNN history and why the Transformer was a leap

Before the Transformer, sequence models were RNNs with a single
fixed-size hidden state vector (one `d_hidden` 1D vector summarizing
everything seen so far). Four overlapping problems:

- Sequential processing was non-parallelizable along the time axis
  (kills GPU utilization).
- Information had to flow through every intermediate hidden state to
  reach distant positions; long-range info gets diluted.
- Backpropagation through time multiplied the same recurrent matrix
  many times, producing vanishing/exploding gradients.
- The fixed-size hidden state was a literal information bottleneck —
  whatever didn't fit through it was lost.

LSTM/GRU partially mitigated some of these (gating tricks for the
gradient/bottleneck issues) but the sequential-processing problem was
fundamental.

Bahdanau (2014) and Luong (2015) added attention as a *bridge* between
encoder and decoder RNNs in machine translation — letting the decoder
attend across all encoder hidden states instead of just the final one.
This solved the encoder→decoder bottleneck but kept the RNNs around.

The 2017 Transformer's audacity was "drop the RNNs entirely; pure
attention can do everything." Required inventing/popularizing
self-attention (Q/K/V from the same sequence), multi-head attention,
positional encodings (since no sequential processing meant no implicit
position), and stacking the whole thing with residuals + layer norms.
The parallelism win over RNNs was so dramatic that the field
restructured around the new architecture within ~18 months.

The Sutton-style "Bitter Lesson" version of this story: an architecture
(RNN) that everyone assumed was *necessary* turned out to be a
constraint people had stopped questioning. Removing it unlocked a new
scaling regime.

### Residual stream / residual connection

After each sub-layer (attention, FFN), the sub-layer's output is added
back to the input that flowed into it. Critically, the addition is to
the *un-normalized* original input — the layer norm only affected the
copy that flowed into the sub-layer. So the residual stream itself
stays un-normalized through the entire stack; it accumulates
contributions from every layer.

Four reasons this is load-bearing:

1. **Gradient flow.** `d/dx (x + f(x)) = 1 + f'(x)`. The `1` term gives
   gradients an unobstructed path back regardless of how the sub-layer
   behaves. Single biggest reason deep transformers train.
2. **Each sub-layer learns a delta, not a replacement.** Easier
   learning problem than reconstructing the full hidden state from
   scratch each layer.
3. **Default behavior is identity.** Sub-layers can effectively "skip"
   themselves by outputting near-zero. Makes depth at-worst-neutral.
4. **The interpretability framing.** The residual stream is a shared
   bus that every sub-layer reads from (via its first matrix +
   normalization) and writes to (via its output matrix + the addition).
   Information accumulates; different `d_model` directions encode
   different kinds of features; sub-layers learn to read from and write
   to specific directions. This framing has become central to
   mechanistic interpretability.

### Residual stream magnitude grows with depth

Confirmed real and observed empirically. There's no operation inside
the block that damps the stream's magnitude — only the input copies to
sub-layers are normalized. So the stream's L2 norm climbs monotonically
through the layers in a trained model.

Doesn't break training because every sub-layer's input is normalized
before the sub-layer sees it — sub-layers operate on a clean
mean-0/variance-1 input regardless of stream magnitude. The stream is
free to grow; nothing downstream cares.

The trailing layer norm at the end of the stack is the only place the
stream itself gets re-normalized — right before the unembedding
projection.

### FFN — what the expand-then-contract is doing

Per-token operation; no cross-token mixing. Two linear layers with a
nonlinear activation between:

```
FFN(x) = W_2 @ activation(W_1 @ x)
```

Shapes: `d_model` → `d_ffn = 4 * d_model` → activation → `d_model`.

`W_1`'s rows function as **feature detectors**: each row dot-products
with the input and produces a scalar firing strength. With
`d_ffn = 4 * d_model`, you have ~4× as many detectors as input
dimensions — room for many specialized features. The activation
**gates** which detectors contribute (ReLU zeros out negatives;
GELU/SwiGLU are smoother variants of the same idea). `W_2` then
**assembles** the surviving firings into the final `d_model`-sized
output by weighting how much each detector contributes to each output
dimension.

Per-block parameter count for FFN: `2 × d_model × 4·d_model =
8 × d_model²`. This is **2× the attention parameter count** per block.
Across the whole model, the FFN dominates the parameter budget.

### Why the activation matters — the collapse problem

Two stacked linear layers with no activation between them collapse
algebraically: `W_2 @ (W_1 @ x) = (W_2 @ W_1) @ x = W_combined @ x`.
A "two-layer" FFN without an activation would be exactly equivalent in
expressive power to a single matrix multiplication. No matter how many
linear layers you stack, the chain reduces to one equivalent matrix.

A linear function can only express linear transformations of the input
— rotations, scalings, shears, projections. It cannot express XOR, the
donut-vs-circle classifier, or any function with curvature. Add a
single nonlinearity in the middle and the collapse breaks; the function
becomes a universal approximator (given enough hidden units).

The activation is the load-bearing magic that turns "stacked matrices"
into "arbitrary function approximators."

### FFN as key-value memory

A popular interpretability framing — supported by some empirical work
— is that the FFN functions as a learned key-value lookup table:

- Each row of `W_1` is a "key" (a learned input pattern to detect).
- Each column of `W_2` is the corresponding "value" (what gets written
  to the residual stream when that key fires).

Under this framing, the FFN's job is "if the residual stream looks like
pattern X, write information Y back into it." Multiplied across
thousands of detectors per layer and dozens of layers, this gives a
massive distributed key-value store of facts and associations.

This is part of why factual knowledge in LLMs is thought to live more
in FFN weights than in attention weights, and why model-editing
techniques often target FFN layers specifically.

### Biases — what they encode and why modern models drop them

A bias on a linear layer is a learned per-output-dimension scalar
added after the matmul. For ReLU specifically, the bias on `W_1` sets
each detector's firing threshold (a unit fires when
`w_i · x + b_i > 0`, i.e. when `w_i · x > -b_i`).

Modern frontier architectures (GPT-NeoX, PaLM, Llama, DeepSeek, etc.)
have largely **dropped biases** in most or all linear layers — no
biases on attention projections, no biases in FFN, no biases anywhere
except inside layer norm (and RMSNorm doesn't even have those — it has
only `gamma`).

Reasoning:

- Empirical: at scale, biases don't measurably contribute to model
  quality. Ablation studies show negligible loss-curve difference.
- Layer norm's `beta` already provides per-dimension additive
  calibration on the input to whatever follows. Bias inside the linear
  layer is partially redundant with that.
- Weight matrices are big enough that whatever a bias would express can
  be encoded in the weights themselves.
- Removing them slightly simplifies optimization (bias gradients have
  different statistics than weight gradients) and saves a small amount
  of memory/compute.

Our current code keeps biases. Fine for a learning project; matches
the original Transformer paper. If we ever wanted to drop them it'd be
a small change with no expected quality cost.

### Layer norm history (clarifying who invented what)

- **2015**: BatchNorm (Ioffe & Szegedy).
- **2016**: LayerNorm (Ba, Kiros, Hinton) — *predates the Transformer
  paper by a year.*
- **2017**: Transformer paper adopts LayerNorm in post-LN configuration.
- **~2019**: Pre-LN displaces post-LN as the standard for trainability
  reasons.
- **2019**: RMSNorm (Zhang & Sennrich).
- **~2022 onward**: RMSNorm becomes default at frontier scale.

So "layer norm came from *Attention Is All You Need*" was incorrect
when stated mid-conversation — the Transformer borrowed the operation
from a pre-existing Hinton-lab paper. The Transformer paper's
contribution on the normalization front was *where* to place norms,
not the operation itself.

### Scaling laws and the Bitter Lesson — what they actually are

- **Scaling laws**: a body of work, with two canonical references —
  Kaplan et al. 2020 (*"Scaling Laws for Neural Language Models"*,
  OpenAI) and Hoffmann et al. 2022 (*Chinchilla*, DeepMind). Kaplan
  established loss-vs-`(N, D, C)` power laws; Chinchilla revised the
  compute-optimal ratio toward smaller models on more tokens.
- **The Bitter Lesson**: not a paper — a one-and-a-half page essay by
  Richard Sutton (March 2019, on his personal site). The argument:
  general methods that scale with computation reliably beat methods
  that bake in human knowledge of the problem. Influential as
  framing, not as formal research.

## What's next

The walkthrough stopped at the FFN exit. The remaining forward-pass
steps not yet covered:

- Block-N exit → trailing layer norm before the unembedding.
- Unembedding projection (`d_model` → `vocab_size` logits).
- Softmax over vocab → probability distribution.
- Sampling strategy (greedy, temperature, top-k, top-p, etc.) at
  inference time; cross-entropy against true next-token at training
  time.

A natural follow-up walkthrough would pick up there. Otherwise the
Stage 18+ implementation work (bigger experiments, possibly the
`iter_params` refactor, possibly RoPE) waits.
