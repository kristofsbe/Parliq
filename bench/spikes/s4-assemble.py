#!/usr/bin/env python3
"""Builds bench/spikes/s4.json from the tool outputs (never from typed numbers).

Inputs: bench/perf/mini-m4/<date>-long-take{-before,,-gpu-load}.json (xtask perf),
bench/spikes/s4/{long_take,trailing,fifteen_min}.json (tests/long_take.rs on mini-m4) and
the e2e verdict given as argv[1]. Run: python3 -I bench/spikes/s4-assemble.py <verdict.json>
"""
import json
import pathlib
import sys

root = pathlib.Path(__file__).resolve().parents[2]
perf = root / "bench/perf/mini-m4"
s4 = root / "bench/spikes/s4"
date = "2026-11-26"


def load(p):
    p = pathlib.Path(p)
    return json.loads(p.read_text()) if p.exists() else None


def by_length(report):
    if not report:
        return None
    out = {}
    for label, v in report["metrics"]["by_length"].items():
        out[label] = {
            "audio_s_p50": v["audio_s"].get("p50"),
            "key_up_to_transcript_ms": {k: v["key_up_to_transcript_ms"].get(k) for k in ("n", "p50", "p95", "max")},
            "fence_ready_to_transcript_ms_I1": {k: v["fence_ready_to_transcript_ms_I1"].get(k) for k in ("p50", "p95")},
            "key_up_to_text_observed_ms_I0_I3": {k: v["key_up_to_text_observed_ms_I0_I3"].get(k) for k in ("p50", "p95")},
        }
    return {
        "commit": report["commit"],
        "load_avg_start": report["config"].get("load_avg_start"),
        "load_avg_end": report["config"].get("load_avg"),
        "pass": report["pass"],
        "checks": {c["name"]: c["pass"] for c in report["checks"]},
        "all_takes": {k: report["metrics"][k] for k in (
            "key_up_to_fence_ready_ms_I0", "fence_ready_to_transcript_ms_I1",
            "key_up_to_transcript_ms", "transcript_to_paste_dispatched_ms_I2",
            "key_up_to_text_observed_ms_I0_I3")},
        "by_length": out,
        "gpu_load": report.get("gpu_load"),
    }


before = load(perf / f"{date}-long-take-before.json")
after = load(perf / f"{date}-long-take.json")
gpu = load(perf / f"{date}-long-take-gpu-load.json")
verdict = load(sys.argv[1]) if len(sys.argv) > 1 else None

record = {
    "spike": "S4",
    "label": "preliminary: mini-m4 (Apple M4), harness edges and in-process tests; never an M1 Pro gate",
    "date": date,
    "release_flatness": {
        "before_engine_a7e3c12": by_length(before),
        "after": by_length(after),
        "after_under_gpu_load": by_length(gpu),
    },
    "engine_in_process": load(s4 / "long_take.json"),
    "trailing_silence_mid_speech_cuts": load(s4 / "trailing.json"),
    "fifteen_minute_take": load(s4 / "fifteen_min.json"),
    "e2e_long_take": None if not verdict else {
        "pass": verdict["pass"],
        "commit": verdict["commit"],
        "assertions": verdict["assertions"],
        "timings": verdict["timings"],
        "mp4": verdict["paths"]["mp4"],
    },
}
(root / "bench/spikes/s4.json").write_text(json.dumps(record, indent=2) + "\n")
print("wrote bench/spikes/s4.json")
