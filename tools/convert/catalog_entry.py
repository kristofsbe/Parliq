#!/usr/bin/env python3
"""Assemble an importable model directory and its catalog manifest from a compiled encoder.

  catalog_entry.py --base crates/parliq-store/catalog/nemotron-en-v2-1120ms.json \
      --models <dir holding the base model's files> --encoder <compiled X.mlmodelc> \
      --id <new id> --display-name <name> --description <export note> \
      --out <import dir> --manifest <new catalog json>

Copies every non-encoder artifact of the base manifest from `--models` (checked against the
base pins), puts the encoder bundle at `encoder-v2/1120ms/<X>.mlmodelc/`, hashes it, and writes
a manifest with the new id, the encoder's pins, no download URL (a local conversion,
`source.export_repo = parliq-local-convert`) and the root digest (04 §6.2). Then:
`cargo xtask model import <import dir> --dev`.
"""
import argparse
import hashlib
import json
import shutil
import sys
from pathlib import Path


def sha256(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        while b := f.read(1 << 24):
            h.update(b)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser()
    for k in ("--base", "--models", "--encoder", "--out", "--manifest"):
        ap.add_argument(k, type=Path, required=True)
    for k in ("--id", "--display-name", "--description"):
        ap.add_argument(k, required=True)
    a = ap.parse_args()

    base = json.loads(a.base.read_text())
    if a.out.exists():
        shutil.rmtree(a.out)
    arts = []
    for art in base["artifacts"]:
        if art["role"] == "encoder":
            continue
        src, dst = a.models / art["path"], a.out / art["path"]
        if src.stat().st_size != art["bytes"] or sha256(src) != art["sha256"]:
            sys.exit(f"{src}: doesn't match the base pin")
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, dst)
        arts.append(art)
    enc_rel = f"encoder-v2/1120ms/{a.encoder.name}"
    shutil.copytree(a.encoder, a.out / enc_rel)
    for f in sorted(p for p in (a.out / enc_rel).rglob("*") if p.is_file()):
        rel = f.relative_to(a.out).as_posix()
        arts.append({"role": "encoder", "path": rel, "bytes": f.stat().st_size,
                     "sha256": sha256(f)})
    arts.sort(key=lambda x: (x["role"] != "encoder", x["path"]))
    lines = sorted((f"{x['sha256']}  {x['path']}\n".encode() for x in arts),
                   key=lambda l: l.split(b"  ", 1)[1])
    root = hashlib.sha256(b"".join(lines)).hexdigest()

    m = dict(base)
    m["id"] = a.id
    m["display_name"] = a.display_name
    m["license"] = {"upstream": base["license"]["upstream"], "export": a.description}
    m["source"] = {
        "upstream_repo": base["source"]["upstream_repo"],
        "upstream_sha": base["source"]["upstream_sha"],
        "export_repo": "parliq-local-convert",
        "export_sha": base["source"]["export_sha"],
        "converter_version": "tools/convert/encoder_palettize.py",
    }
    m.pop("download", None)
    m["artifacts"] = arts
    m["root_sha256"] = root
    a.manifest.write_text(json.dumps(m, indent=2, ensure_ascii=False) + "\n")
    print(f"{a.out}: {len(arts)} artifacts, root {root}")


if __name__ == "__main__":
    main()
