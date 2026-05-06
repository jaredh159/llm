#!/usr/bin/env python3
"""Generate a synthetic events.jsonl that looks like a realistic training run.

Not part of the integration — just makes the dashboard render something
plausible without a real run. Mirrors the schema in PLAN.md.
"""
import json
import math
import random
from pathlib import Path

random.seed(0)

NUM_STEPS = 20_000
LOG_EVERY = 200
GENERATE_EVERY = 5_000
CHECKPOINT_EVERY = 5_000
WARMUP_STEPS = 500
PEAK_LR = 7e-3
GRAD_CLIP = 1.0
NUM_LAYERS = 6
MS_PER_STEP_BASE = 28.0
OUT = Path(__file__).parent / "events.jsonl"


def lr_at(step: int) -> float:
    if step < WARMUP_STEPS:
        return PEAK_LR * (step + 1) / WARMUP_STEPS
    progress = (step - WARMUP_STEPS) / (NUM_STEPS - WARMUP_STEPS)
    return PEAK_LR * 0.5 * (1 + math.cos(math.pi * progress))


def loss_at(step: int) -> float:
    """Decaying curve with a plateau in the middle, matching the v2 description."""
    plateau_floor = 6.18  # the unigram floor mentioned in CLAUDE.md
    if step < 2_000:
        # rapid drop from ~9 down past the unigram floor
        base = 9.0 - 4.0 * (step / 2_000)  # 9 -> 5
    elif step < 8_000:
        # plateau just under the unigram floor (mimicking the slow attention emergence)
        progress = (step - 2_000) / 6_000
        base = 5.0 - 0.5 * progress  # 5 -> 4.5
    else:
        # post-plateau, attention starts contributing
        progress = (step - 8_000) / (NUM_STEPS - 8_000)
        base = 4.5 - 1.4 * progress  # 4.5 -> 3.1
    noise = random.gauss(0, 0.08)
    return max(0.5, base + noise)


def grad_norm_at(step: int) -> float:
    if step < 500:
        base = 5.0 - 0.005 * step  # 5 -> 2.5
    else:
        # settles around 0.6, occasional spikes
        base = 0.6 + 0.3 * math.exp(-step / 10_000)
    spike = 3.0 if random.random() < 0.02 else 0.0
    return max(0.1, base + spike + random.gauss(0, 0.1))


def attention_entropy_at(step: int):
    # Each layer's mean entropy decreases as attention sharpens; deeper layers
    # specialize earlier. Layer 0 stays diffuse longest.
    max_ent = math.log(128)  # uniform over context_len
    out = []
    for layer in range(NUM_LAYERS):
        # depth-dependent decay
        decay = 1.0 - 0.6 * (layer / (NUM_LAYERS - 1)) * (1 - math.exp(-step / 6_000))
        # also overall sharpening
        sharpen = math.exp(-step / 12_000)
        ent = max_ent * (0.85 * decay + 0.15 * sharpen) * 0.55
        ent += random.gauss(0, 0.03)
        out.append(round(max(0.05, ent), 4))
    return out


SAMPLES = [
    "in the time of the apostles, and was seen of many in the meetings, "
    "and there was a great convincement of the truth that day.",
    "and the friends were gathered together, and there came a man "
    "in the spirit of God, and he spake unto them in great power.",
    "and i was moved of the lord to declare against the wickedness "
    "of the priests, and they hated me for it, but the lord upheld me.",
    "and after this i passed into the country of derbyshire, where "
    "many were convinced, and meetings were settled in the truth.",
]


def main():
    events = []
    elapsed = 0.0
    ms_per_step = MS_PER_STEP_BASE

    # run_start
    events.append({
        "event": "run_start",
        "ts": "2026-05-06T13:25:11.234Z",
        "elapsed_s": 0.0,
        "run_id": "2026-05-06T13-25-11",
        "git_commit": "a5148c2",
        "git_dirty": True,
        "resumed_from_step": 0,
        "config": {
            "seed": 42,
            "num_merges": 8192,
            "context_len": 128,
            "d_model": 128,
            "num_heads": 8,
            "d_ff": 512,
            "num_layers": NUM_LAYERS,
            "max_seq_len": 128,
            "peak_lr": PEAK_LR,
            "num_steps": NUM_STEPS,
            "warmup_steps": WARMUP_STEPS,
            "grad_clip": GRAD_CLIP,
            "checkpoint_every": CHECKPOINT_EVERY,
            "log_every": LOG_EVERY,
            "generate_every": GENERATE_EVERY,
            "num_eval_windows": 32,
            "eval_seed": 123,
        },
        "corpus": {
            "paths": ["fox.txt", "penn.txt", "barclay.txt"],
            "docs": [
                {"path": "fox.txt", "bytes": 2539303, "tokens": 587234},
                {"path": "penn.txt", "bytes": 412006, "tokens": 95821},
                {"path": "barclay.txt", "bytes": 318442, "tokens": 73140},
            ],
            "total_tokens": 756195,
            "vocab_size": 8449,
            "eos_id": 8448,
            "held_out_tokens": 37810,
        },
    })

    # main loop
    for step in range(0, NUM_STEPS + 1, LOG_EVERY):
        if step == 0:
            continue
        # advance wall clock
        # mild perf wobble around the base
        ms_per_step = MS_PER_STEP_BASE + random.gauss(0, 0.4)
        elapsed += LOG_EVERY * ms_per_step / 1000.0

        train_loss = loss_at(step)
        gn = grad_norm_at(step)

        events.append({
            "event": "train_step",
            "elapsed_s": round(elapsed, 3),
            "step": step,
            "loss": round(train_loss, 4),
            "lr": round(lr_at(step), 6),
            "grad_norm": round(gn, 4),
            "grad_clipped": gn > GRAD_CLIP,
            "ms_per_step": round(ms_per_step, 2),
        })

        # eval at the same cadence
        train_eval = loss_at(step) - 0.05  # train-eval slightly easier (memorized)
        held_out = train_eval + 0.15 + 0.5 * (step / NUM_STEPS)  # gap widens
        events.append({
            "event": "eval",
            "elapsed_s": round(elapsed, 3),
            "step": step,
            "train_eval_loss": round(train_eval + random.gauss(0, 0.03), 4),
            "held_out_eval_loss": round(held_out + random.gauss(0, 0.04), 4),
            "attention_entropy_per_layer": attention_entropy_at(step),
        })

        if step % GENERATE_EVERY == 0:
            sample_idx = (step // GENERATE_EVERY - 1) % len(SAMPLES)
            events.append({
                "event": "sample",
                "elapsed_s": round(elapsed, 3),
                "step": step,
                "prompt": "When the light of Christ first appeared",
                "completion": SAMPLES[sample_idx],
                "num_tokens": 40,
                "stopped_on_eos": False,
            })

        if step % CHECKPOINT_EVERY == 0:
            events.append({
                "event": "checkpoint",
                "elapsed_s": round(elapsed, 3),
                "step": step,
                "path": "checkpoint.bin",
                "size_bytes": 40_837_754,
            })

    # one note partway through (simulates a manual annotation)
    note_idx = next(i for i, e in enumerate(events) if e.get("step") == 8000 and e["event"] == "train_step")
    events.insert(note_idx + 1, {
        "event": "note",
        "elapsed_s": events[note_idx]["elapsed_s"],
        "step": 8000,
        "text": "loss broke through the unigram floor here — attention seems to be kicking in",
    })

    # graceful exit
    events.append({
        "event": "run_end",
        "elapsed_s": round(elapsed, 3),
        "step": NUM_STEPS,
        "reason": "completed",
        "final_train_loss": round(loss_at(NUM_STEPS), 4),
        "final_held_out_eval_loss": round(loss_at(NUM_STEPS) + 0.65, 4),
        "ms_per_step_avg": MS_PER_STEP_BASE,
    })

    with OUT.open("w") as f:
        for e in events:
            f.write(json.dumps(e) + "\n")
    print(f"wrote {len(events)} events to {OUT}")


if __name__ == "__main__":
    main()
