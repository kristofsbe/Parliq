#!/usr/bin/env python3
"""Writes a `cargo xtask bench` spec over the S2c clips (80 `say` clips, 12's terms) plus the
e2e fixtures, for comparing encoder exports (ADR-104):

  python3 bench/specs/s2c_spec.py <s2c wav dir> <model id>... > results/encoder-ab.json
  cargo xtask bench results/encoder-ab.json

The WAVs aren't committed (fixtures/s2c/wav.sha256 pins them; bench/spikes/s2c/make_clips.py
renders them on a Mac), so the spec carries absolute paths and isn't committed either.
"""
import json
import sys
from pathlib import Path

root = Path(__file__).resolve().parents[2]
wavs, models = Path(sys.argv[1]).resolve(), sys.argv[2:]
clips = json.loads((root / "bench/spikes/s2c/clips.json").read_text())["clips"]
spec = {
    "name": "encoder-ab",
    "description": "Encoder exports A/B over the S2c clips and the e2e fixtures (ADR-104).",
    "candidates": [{"model": m} for m in models],
    "items": [{"glob": "fixtures/e2e/*.wav", "references": {"hello": "Hello world."}}]
    + [{"id": c["id"], "path": str(wavs / f"{c['id']}.wav"), "reference": c["text"],
        "expected_terms": c.get("terms", []), "tags": [c["set"]]} for c in clips],
    "passes": 1,
}
json.dump(spec, sys.stdout, indent=2)
print()
