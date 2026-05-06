# claude-explore — training observability scaffolding

Exploratory work for: (1) an LLM-friendly training log format, and (2) a
live dashboard the user can refresh during training. None of the committed
Rust files have been modified.

## Files

- **`PLAN.md`** — the format spec, run-directory layout, and integration
  steps. Read this first.
- **`train.rs.proposed`** — copy of `src/bin/train.rs` annotated with `// +++`
  comments showing exactly where each emit call goes.
- **`event_logger.rs.proposed`** — sketch of the new `src/event_logger.rs`
  module (append-only JSONL writer, ~120 lines).
- **`dashboard/`** — static HTML+JS dashboard. No build step.
- **`runs/demo/events.jsonl`** — synthetic 20k-step run so the dashboard
  renders something realistic out of the box.
- **`runs/demo/generate_fixture.py`** — script that produced the fixture.

## Try the dashboard

```sh
cd claude-explore
python3 -m http.server 8000
# open http://localhost:8000/dashboard/
```

It defaults to the bundled fixture (`../runs/demo/events.jsonl`). Once the
real training binary is emitting events, point at a real run via:

```
http://localhost:8000/dashboard/?file=../runs/2026-05-06T13-25-11/events.jsonl
```

or wire up `runs/latest` as a symlink (see `train.rs.proposed`) and use
`?file=../runs/latest/events.jsonl`.

## Try the post-hoc analysis

The format is just JSONL — pipe `events.jsonl` into any LLM with a prompt
along the lines of:

> This is a JSONL training log. Every line is one event with an `event`
> field. Summarize the run: total steps, final train/held-out losses,
> the train/held-out gap trajectory, any grad-clip saturation periods,
> attention-entropy progression per layer, and notable plateaus or
> regime changes. Quote specific step numbers.

A 3-day run is roughly 5 MB at the cadences in `PLAN.md` — fits in a
single long-context call. For shorter contexts, downsample by keeping
every Nth `train_step` and all other event types.

## What's *not* here

- No edits to `src/` — integration is a follow-up task.
- No `serde_json` dep added yet — `Cargo.toml` change is part of the
  integration step.
- No `runs/` `.gitignore` entry — same.

## Integration checklist

Concrete steps to land this in the project. Do them in order — each later
step assumes the earlier ones are done.

### 1. Cargo + gitignore

- [ ] Add `serde_json = "1"` under `[dependencies]` in `Cargo.toml`.
- [ ] Add `runs/` to `.gitignore`.

### 2. New module: `src/event_logger.rs`

- [ ] Copy `claude-explore/event_logger.rs.proposed` → `src/event_logger.rs`.
      It's ~120 lines, no committed code depends on it yet, so just paste.
- [ ] Add `pub mod event_logger;` to `src/lib.rs`.
- [ ] Decide whether to keep the inline ISO-timestamp shim or pull in
      `chrono`. Either is fine — the shim is self-contained and
      dependency-free; chrono is more conventional. Don't bikeshed.

### 3. Plumb unclipped grad norm out of `train_step_adam`

The current signature returns only `loss: f32` and discards the value
returned by `clip_grad_norm`. We need it on every `train_step` event.

- [ ] In `src/training.rs`, change `train_step_adam` to return
      `(f32, f32)` — `(loss, unclipped_grad_norm)`.
- [ ] Update the two existing call sites (the binary and any tests) to
      destructure both values. The binary's existing call becomes
      `let (loss, grad_norm) = train_step_adam(...);`.

### 4. Wire emits into `src/bin/train.rs`

Use `claude-explore/train.rs.proposed` as the reference — every added
line is marked with `// +++`. The events to add, in order of appearance:

- [ ] At startup: `EventLogger::open(new_run_dir("runs"))`. Optionally
      maintain a `runs/latest` symlink for the dashboard's default view.
- [ ] After tokenizer + model are built: emit `run_start` with full
      config + corpus inventory. Flush.
- [ ] In the `step % LOG_EVERY == 0` block: track a `window_start: Instant`
      to compute `ms_per_step` over the just-finished window, then emit
      one `train_step` event and one `eval` event. Flush.
- [ ] In the `step % GENERATE_EVERY == 0` block: emit a `sample` event
      with `prompt`, `completion`, `num_tokens`, `stopped_on_eos`. Flush.
- [ ] In the checkpoint-save block: emit a `checkpoint` event with
      `path` and `size_bytes`. Flush.
- [ ] After the training loop exits cleanly: emit `run_end` with
      `reason: "completed"` and final stats. Flush.

### 5. Resumed-run policy

- [ ] Decide: append to the existing run dir (preserves full trajectory
      in one file), or open a new run dir per `cargo run`. The proposed
      sketch opens a new dir each time. Appending is recommended for
      Stage 19 since the whole point is to keep the loss curve
      continuous across kills/restarts.
- [ ] If appending: persist `run_dir` inside the checkpoint and reopen
      it on resume. Otherwise: keep the proposed behavior, and the
      analysis tool will need to stitch multiple run dirs by
      `resumed_from_step`.

### 6. (Optional) `--note "..."` CLI flag

- [ ] Accept a `--note` arg; if present, emit a `note` event right after
      `run_start`. Useful for marking "I changed X, restarting."

### 7. Stage 19 follow-ups (fields the schema is already shaped for)

These fields are reserved in the schema but emit empty/dummy values until
the corresponding Stage 19 work lands. Fill them in as each phase ships:

- [ ] **Phase 1 (EOS):** populate `corpus.eos_id` and the multi-doc
      `corpus.docs[]` entries; update `sample.stopped_on_eos`.
- [ ] **Phase 2 (held-out split):** populate `corpus.held_out_tokens` and
      compute `eval.held_out_eval_loss` from a separate held-out window
      set. Until then, the proposed sketch sets it equal to
      `train_eval_loss` so the dashboard renders without errors.
- [ ] **Phase 3 (attention entropy):** compute per-layer mean entropy
      during eval and put it on `eval.attention_entropy_per_layer`. The
      dashboard's entropy chart is empty until this lands.

### 8. Verify end-to-end

- [ ] Run `cargo run --release --bin train` for ~1k steps.
- [ ] Confirm `runs/<timestamp>/events.jsonl` exists and is valid JSONL
      (`python3 -c "import json; [json.loads(l) for l in open('runs/<...>/events.jsonl')]"`).
- [ ] Start `python3 -m http.server 8000` from the repo root, open
      `http://localhost:8000/claude-explore/dashboard/?file=../../runs/latest/events.jsonl`,
      confirm charts render and update on poll.
- [ ] Pipe the JSONL into an LLM with the post-hoc prompt above; confirm
      the summary makes sense.

### 9. Cleanup

- [ ] Once integrated and confirmed, delete `claude-explore/` (or move
      the dashboard to its permanent home — e.g. `tools/dashboard/`).
