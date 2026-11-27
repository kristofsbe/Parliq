#!/usr/bin/env python3
"""S6: integrates powermetrics plists (NUL-separated, 10 §2.3) against the bench scorecards.

usage: s6-assemble.py <results/s6/<run>>   (written by s6-energy.sh)
"""
import json
import plistlib
import sys
from pathlib import Path

MODELS = ["nemotron-en-v2-1120ms", "nemotron-en-ort-1120ms-int8"]


def samples(path):
    """(elapsed_s, soc_w) per sample: CPU + GPU + ANE power, from each plist's own elapsed_ns."""
    out = []
    for chunk in Path(path).read_bytes().split(b"\0"):
        chunk = chunk.strip()
        if not chunk:
            continue
        try:
            d = plistlib.loads(chunk)
        except Exception:
            continue  # a truncated last document after SIGINT
        p = d.get("processor", {})
        mw = p.get("combined_power")
        if mw is None:
            mw = sum(p.get(k, 0.0) for k in ("cpu_power", "gpu_power", "ane_power"))
        dt = d.get("elapsed_ns", 0) / 1e9
        if dt > 0:
            out.append((dt, mw / 1000.0))
    return out


def main(run):
    run = Path(run)
    report = {"run": str(run), "candidates": {}}
    for m in MODELS:
        base = samples(run / f"{m}-baseline.plist")
        live = samples(run / f"{m}-run.plist")
        sc = json.loads((run / f"{m}-scorecard.json").read_text())
        cand = sc["candidates"][0]
        card = cand["scorecard"]
        res = cand.get("resources") or {}
        base_w = sum(dt * w for dt, w in base) / max(sum(dt for dt, _ in base), 1e-9)
        wall = sum(dt for dt, _ in live)
        raw_j = sum(dt * w for dt, w in live)
        net_j = raw_j - base_w * wall
        audio_min = card["total_audio_sec"] / 60.0
        billed_mj = res.get("energy_mj")
        measured_min = (res.get("wall_ms") or 0) / 60000.0
        net_w = net_j / wall if wall else None
        report["candidates"][m] = {
            "backend": cand["backend"],
            "baseline_w": base_w,
            "run_wall_s": wall,
            "soc_energy_raw_j": raw_j,
            "soc_energy_net_j": net_j,
            "soc_energy_raw_j_per_audio_min": raw_j / audio_min if audio_min else None,
            "soc_energy_net_j_per_audio_min": net_j / audio_min if audio_min else None,
            "soc_energy_net_j_per_wall_min": net_j / (wall / 60) if wall else None,
            "process_billed_mj_measured": billed_mj,
            "process_billed_mj_per_min": card.get("process_billed_energy_mj_per_min"),
            # Criterion 1: process-billed vs net SoC over the measured passes, by rate
            # (the powermetrics window also covers spawn, load and prewarm).
            "billed_over_net_soc_rate": (
                (card["process_billed_energy_mj_per_min"] / 1000.0) / (net_w * 60)
                if card.get("process_billed_energy_mj_per_min") and net_w
                else None
            ),
            "measured_wall_min": measured_min,
            "cpu_s_per_audio_min": card.get("cpu_s_per_audio_min"),
        }
    a, c = (report["candidates"][m] for m in MODELS)
    if a["soc_energy_net_j_per_audio_min"] and c["soc_energy_net_j_per_audio_min"]:
        saving = 1 - a["soc_energy_net_j_per_audio_min"] / c["soc_energy_net_j_per_audio_min"]
        report["ane_vs_cpu_net_saving"] = saving
        report["criterion_2_pass"] = saving >= 0.30 and a["soc_energy_net_j_per_audio_min"] <= 18
    (run / "report.json").write_text(json.dumps(report, indent=2))
    lines = [f"# S6 energy attribution · {run.name}", "",
             "| | " + " | ".join(MODELS) + " |", "|---|---|---|"]
    keys = ["backend", "baseline_w", "run_wall_s", "soc_energy_raw_j_per_audio_min",
            "soc_energy_net_j_per_audio_min", "soc_energy_net_j_per_wall_min",
            "process_billed_mj_per_min", "billed_over_net_soc_rate", "cpu_s_per_audio_min"]
    for k in keys:
        vals = [report["candidates"][m].get(k) for m in MODELS]
        fmt = lambda v: f"{v:.3f}" if isinstance(v, float) else str(v)
        lines.append(f"| {k} | " + " | ".join(fmt(v) for v in vals) + " |")
    if "ane_vs_cpu_net_saving" in report:
        lines += ["", f"ANE vs ORT CPU net SoC saving per audio minute: {report['ane_vs_cpu_net_saving']:.1%} "
                      f"(criterion 2: ≥ 30 % and ≤ 18 J/min → {'pass' if report['criterion_2_pass'] else 'fail'})."]
    (run / "report.md").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main(sys.argv[1])
