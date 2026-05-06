# Training run logging — design

Two consumers, one file:

1. **Post-hoc LLM analysis** — after a 2–3 day run, an agent skims the file and
   summarizes loss progression, eval gap, plateaus, grad-clip saturation, etc.
2. **Live dashboard** — a static webpage polls the file every few seconds and
   draws charts while training is happening.

A single append-only `events.jsonl` file feeds both. No second pipe, no
duplicated state, no race between the dashboard and the post-hoc tool.

## Why JSONL

- **Append-only.** One `write_all + sync_all` per event. A SIGINT mid-run
  leaves a valid file (worst case: a truncated final line, which both the
  dashboard parser and an LLM trivially handle).
- **Schema-tagged.** Every line carries an `event` discriminator, so heterogeneous
  records (train_step, eval, sample, checkpoint, note) coexist without a
  rigid columnar schema.
- **LLM-skimmable.** An agent can `grep '"event":"eval"'`, `tail -200`, or
  feed the whole file into a model. JSON keys are self-documenting; the
  agent doesn't need a separate schema doc to make sense of it.
- **Dashboard-friendly.** `fetch('events.jsonl').then(r => r.text())` then
  `split('\n').map(JSON.parse)`. No parser, no codegen.
- **Robust to growing.** A 3-day run at `LOG_EVERY = 200` is ~2k train_step
  lines + 2k eval lines + a few hundred others. Total file size: under 5 MB
  even with attention-entropy arrays. Trivially small for `fetch`.

## Run layout on disk

```
runs/
  2026-05-06T13-25-11/                 # ISO-ish timestamp, sortable, no colons
    events.jsonl                       # the log
    config.json                        # snapshot of hyperparameters (dup of run_start.config, but easy for diffing across runs)
    checkpoint.bin -> ../../checkpoint.bin   # symlink, optional
```

The training binary picks the run directory at startup. Resumed runs append to
the existing `events.jsonl` (don't start a new one). The `run_start` event for
a resumed run carries `resumed_from_step > 0` so the analysis tool can stitch
the continuation correctly.

A top-level `runs/latest` symlink points at the most recent run dir for the
dashboard's default view.

## Event schema

Common fields on every line:

| Field       | Type    | Notes                                                      |
|-------------|---------|------------------------------------------------------------|
| `event`     | string  | discriminator — see types below                            |
| `elapsed_s` | float   | seconds since `run_start.ts` (current run only — not cumulative across resumes) |
| `step`      | int     | training step (omitted on `run_start`)                     |

Wall-clock timestamps live on `run_start` only; everything else uses
`elapsed_s`. Reasoning: `elapsed_s` is what charts want, and ISO strings on
every line are pure overhead.

### `run_start` (first line of every run, including resumes)

```json
{
  "event": "run_start",
  "ts": "2026-05-06T13:25:11.234Z",
  "elapsed_s": 0.0,
  "run_id": "2026-05-06T13-25-11",
  "git_commit": "a5148c2",
  "git_dirty": true,
  "resumed_from_step": 0,
  "config": {
    "seed": 42,
    "num_merges": 8192,
    "context_len": 128,
    "d_model": 128,
    "num_heads": 8,
    "d_ff": 512,
    "num_layers": 6,
    "max_seq_len": 128,
    "peak_lr": 0.007,
    "num_steps": 300000,
    "warmup_steps": 3000,
    "grad_clip": 1.0,
    "checkpoint_every": 5000,
    "log_every": 200,
    "generate_every": 5000,
    "num_eval_windows": 32,
    "eval_seed": 123
  },
  "corpus": {
    "paths": ["fox.txt"],
    "docs": [
      { "path": "fox.txt", "bytes": 2539303, "tokens": 587234 }
    ],
    "total_tokens": 587234,
    "vocab_size": 8448,
    "eos_id": 8448,
    "held_out_tokens": 29361
  }
}
```

### `train_step` (every `LOG_EVERY` steps)

```json
{
  "event": "train_step",
  "elapsed_s": 12.34,
  "step": 200,
  "loss": 5.6234,
  "lr": 0.00233,
  "grad_norm": 1.45,
  "grad_clipped": true,
  "ms_per_step": 28.4
}
```

`grad_norm` is the **unclipped** L2 norm. `grad_clipped` = `grad_norm > grad_clip`.
`ms_per_step` is the wall-clock average over the just-finished `LOG_EVERY` window
(not cumulative — local rate is what reveals slowdowns).

### `eval` (every `LOG_EVERY` or its own cadence)

```json
{
  "event": "eval",
  "elapsed_s": 12.34,
  "step": 200,
  "train_eval_loss": 5.62,
  "held_out_eval_loss": 5.71,
  "attention_entropy_per_layer": [1.84, 1.62, 1.41, 1.23, 1.10, 0.95]
}
```

Two eval losses on one event so the train-eval vs held-out gap (the
memorization signal Stage 19 cares about) is one subtraction away.

`attention_entropy_per_layer` is the mean entropy of the attention
distribution averaged over heads, query positions, and the eval batch — one
scalar per layer. Layer 0 first.

### `sample` (every `GENERATE_EVERY` steps)

```json
{
  "event": "sample",
  "elapsed_s": 100.5,
  "step": 5000,
  "prompt": "When the light of Christ first appeared",
  "completion": "in the time of the apostles, ...",
  "num_tokens": 40,
  "stopped_on_eos": false
}
```

### `checkpoint`

```json
{
  "event": "checkpoint",
  "elapsed_s": 200.5,
  "step": 5000,
  "path": "checkpoint.bin",
  "size_bytes": 40837754
}
```

### `note` (manual, optional — for human annotations)

```json
{
  "event": "note",
  "elapsed_s": 1234.5,
  "step": 50000,
  "text": "killed because lr was wrong; restarting with peak_lr=3e-3"
}
```

Useful for marking "I changed something" without parsing through git history later.

### `run_end` (graceful exit only)

```json
{
  "event": "run_end",
  "elapsed_s": 86400.0,
  "step": 300000,
  "reason": "completed",
  "final_train_loss": 3.2,
  "final_held_out_eval_loss": 3.5,
  "ms_per_step_avg": 28.4
}
```

Absent if the process was killed mid-run. The dashboard uses "no `run_end`
+ no recent events" as the "run died" signal.

## Atomicity & durability

Each event is one line ending in `\n`. The writer:

1. Serializes to a `String`.
2. Writes the whole string + `\n` in a single `write_all`.
3. Flushes (no `sync_all` per line — too slow). Relies on a flush every
   `LOG_EVERY` window which is plenty for our cadence.

A truncated trailing line is the only failure mode. Dashboard parser drops
malformed lines silently; LLM analyzers can do the same.

## Dashboard

`claude-explore/dashboard/index.html` is a static page. Run any static file
server pointing at `claude-explore/`:

```
python3 -m http.server 8000 --directory claude-explore
# then open http://localhost:8000/dashboard/
```

It defaults to `../runs/demo/events.jsonl` (the bundled fixture) and accepts
a `?file=...` query param to point elsewhere. For real runs, drop a symlink:

```
ln -sfn /Users/jared/jaredh159/llm/runs claude-explore/runs
# or just point ?file= at an absolute path the server can resolve
```

Polls the file every 3 seconds (configurable). Re-fetches the whole thing
each time — a 3-day file is small enough that this is cheaper than
implementing range-based incremental fetches.

Charts:

- **Loss vs step** — train_step.loss, eval.train_eval_loss, eval.held_out_eval_loss. Y-axis log.
- **Grad norm vs step** — with a dashed horizontal at the clip threshold.
- **Learning rate vs step** — sanity-check the schedule.
- **Per-layer attention entropy vs step** — one line per layer; tracks circuit emergence.
- **ms/step vs step** — perf regression watchdog.

Sidebar:

- Header: run id, git commit, elapsed time, current step / num_steps, latest losses.
- Timeline: checkpoints, samples (click to expand), notes.

## Post-hoc LLM analysis

Drop `events.jsonl` into a model with a prompt like:

> "This is a JSONL training log. Every line is one event with an `event`
> field. Summarize the run: total steps, final train/held-out losses, the
> train/held-out gap trajectory, any grad-clip saturation periods, attention
> entropy progression per layer, and notable plateaus or regime changes.
> Quote specific step numbers."

A 3-day run is ~5 MB — fits in a single context for the long-context models.
For shorter context, a simple downsampler (keep every Nth `train_step`, all
others) bisects the file size cleanly without losing structure.

## Integration steps (for the agent who picks this up later)

1. Add a `runs/` entry to `.gitignore`.
2. Create `src/event_logger.rs`. Public surface:
   - `pub struct EventLogger { file: BufWriter<File>, run_started_at: Instant }`
   - `pub fn create(run_dir: &Path) -> io::Result<Self>` — opens `events.jsonl` in append mode
   - `pub fn emit(&mut self, event: &serde_json::Value)` — adds `elapsed_s`, writes one line
   - Convenience methods or just let the call sites build `serde_json::json!({...})` inline.
3. In `src/bin/train.rs`:
   - At startup, build run dir under `runs/`. Open the logger.
   - Emit `run_start` once with full config + corpus inventory.
   - In the training loop, at the existing `step % LOG_EVERY == 0` block,
     emit `train_step` and `eval` events instead of (or in addition to) the
     `eprintln!`.
   - Keep an EMA / window timer to compute `ms_per_step` per `LOG_EVERY` window.
   - Plumb the unclipped grad norm out of `train_step_adam` (already returned by
     `clip_grad_norm`; `train_step_adam` currently discards it).
   - At `step % GENERATE_EVERY == 0`, emit `sample`.
   - At checkpoint save, emit `checkpoint`.
   - On graceful exit (end of `for` loop), emit `run_end`.
4. Decide on the resumed-run policy: append to existing run dir (preserve full
   trajectory) vs start a new dir keyed off the resume step. Recommended:
   append, with `resumed_from_step` on the new `run_start`.
5. Optionally add a CLI flag for `--note "..."` so the user can drop a
   note event when restarting after a manual change.

The `claude-explore/train.rs.proposed` file shows exactly where each of
these emit calls lands in the current binary.
