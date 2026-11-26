#!/usr/bin/env python3
"""Nemotron EN predictor + joint weights -> decoder.parliq-bin (04 §3.4 step 3, §4.1; S2b).

Dev-time only. Reads the pinned upstream FP32 checkpoint, checks it against the architecture in
the checkpoint's own NeMo config and against the FluidInference Core ML FP16 weights, and writes
the flat FP32 tensor pack that `parliq_decode::DecoderWeights` loads. Optionally writes a golden
file from PyTorch's own `nn.LSTM` / `nn.Linear` for the Rust parity test.

    tools/convert/decoder_bin.py --out decoder.parliq-bin \
        [--cache ~/.cache/parliq-convert/nemotron-en-ebe59e5a8171] \
        [--coreml-weights DIR]   # holds decoder.weight.bin and joint.weight.bin (S1 fetch)
        [--golden decoder-golden.json]   # needs torch

Needs numpy; `--golden` also needs torch (see tools/convert/README.md for the venv).
The format is documented in tools/convert/README.md. The output is byte-for-byte deterministic.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import struct
import sys
import urllib.request
from pathlib import Path

import numpy as np

REPO = "nvidia/nemotron-speech-streaming-en-0.6b"
COMMIT = "ebe59e5a817142986528bbbee5dba8db7b38ed50"
FILE = "model.safetensors"
URL = f"https://huggingface.co/{REPO}/resolve/{COMMIT}/{FILE}"
SHA256 = "bddd8a7300826efd19cf7e01f1c7db8402bed6786fc4c7739632894f69c71473"
SIZE = 2472413604
CONVERTER = "parliq-convert-decoder-bin-1"  # bump when the output changes

VOCAB = 1024  # non-blank pieces
BLANK = 1024
ENC = 1024
PRED = 640
JOINT = 640
LAYERS = 2

MAGIC = b"PQDECBIN"
VERSION = 1
DTYPE_F32 = 1
ACT_RELU = 1
HEADER = 64
ENTRY = 64
ALIGN = 64

# Upstream (transformers port of the .nemo) name -> NeMo module, for the README and errors.
NEMO_NAMES = {
    "decoder.embedding.weight": "decoder.prediction.embed.weight",
    "decoder.lstm.*": "decoder.prediction.dec_rnn.lstm.*",
    "encoder_projector.*": "joint.enc.*",
    "decoder.decoder_projector.*": "joint.pred.*",
    "joint.head.*": "joint.joint_net.2.*",
}


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        while chunk := f.read(1 << 24):
            h.update(chunk)
    return h.hexdigest()


def fetch(cache: Path) -> Path:
    cache.mkdir(parents=True, exist_ok=True)
    path = cache / FILE
    if not path.exists() or path.stat().st_size != SIZE:
        part = cache / (FILE + ".partial")
        print(f"downloading {URL}", file=sys.stderr)
        urllib.request.urlretrieve(URL, part)
        os.replace(part, path)
    digest = sha256_file(path)
    if digest != SHA256:
        sys.exit(f"{path}: sha256 {digest}, pinned {SHA256}")
    return path


def read_safetensors(path: Path, names: list[str]) -> dict[str, np.ndarray]:
    with path.open("rb") as f:
        (n,) = struct.unpack("<Q", f.read(8))
        header = json.loads(f.read(n))
    base = 8 + n
    mm = np.memmap(path, dtype=np.uint8, mode="r")
    out = {}
    for name in names:
        meta = header.get(name)
        if meta is None:
            sys.exit(f"checkpoint lacks {name}")
        if meta["dtype"] != "F32":
            sys.exit(f"{name}: dtype {meta['dtype']}, expected F32")
        a, b = meta["data_offsets"]
        arr = np.frombuffer(mm[base + a : base + b], dtype="<f4").reshape(meta["shape"])
        out[name] = np.array(arr, dtype=np.float32)
    return out


def load_upstream(path: Path) -> dict[str, np.ndarray]:
    names = ["decoder.embedding.weight"]
    for l in range(LAYERS):
        names += [f"decoder.lstm.{k}_l{l}" for k in ("weight_ih", "weight_hh", "bias_ih", "bias_hh")]
    names += [
        "encoder_projector.weight",
        "encoder_projector.bias",
        "decoder.decoder_projector.weight",
        "decoder.decoder_projector.bias",
        "joint.head.weight",
        "joint.head.bias",
    ]
    t = read_safetensors(path, names)
    expect = {
        "decoder.embedding.weight": (VOCAB + 1, PRED),
        "encoder_projector.weight": (JOINT, ENC),
        "encoder_projector.bias": (JOINT,),
        "decoder.decoder_projector.weight": (JOINT, PRED),
        "decoder.decoder_projector.bias": (JOINT,),
        "joint.head.weight": (VOCAB + 1, JOINT),
        "joint.head.bias": (VOCAB + 1,),
    }
    for l in range(LAYERS):
        expect[f"decoder.lstm.weight_ih_l{l}"] = (4 * PRED, PRED)
        expect[f"decoder.lstm.weight_hh_l{l}"] = (4 * PRED, PRED)
        expect[f"decoder.lstm.bias_ih_l{l}"] = (4 * PRED,)
        expect[f"decoder.lstm.bias_hh_l{l}"] = (4 * PRED,)
    for k, shape in expect.items():
        if t[k].shape != shape:
            sys.exit(f"{k}: shape {t[k].shape}, expected {shape}")
    # NeMo config: blank_as_pad=true, so the blank row is the zero padding embedding and priming
    # the predictor with blank equals NeMo's `y=None` start (zero input).
    if np.any(t["decoder.embedding.weight"][BLANK] != 0):
        sys.exit("embedding row for blank is not zero (blank_as_pad)")
    return t


def tensors(t: dict[str, np.ndarray]) -> list[tuple[str, np.ndarray]]:
    """The pack, in file order (gate order i, f, g, o as in PyTorch).

    Layer 0's input is always an embedding row, so its input half collapses into a per-token
    table `lstm.0.in` = embed·W_ih0ᵀ + b_ih0 + b_hh0, accumulated in float64 and rounded once;
    layer 0 then only needs W_hh0 at run time (19.7 MB of weights per step instead of 26.2 MB).
    Later layers keep [W_ih | W_hh] so one matrix-vector product covers both inputs."""
    f64 = lambda k: t[k].astype(np.float64)
    table = f64("decoder.embedding.weight") @ f64("decoder.lstm.weight_ih_l0").T
    table += f64("decoder.lstm.bias_ih_l0") + f64("decoder.lstm.bias_hh_l0")
    out = [("lstm.0.in", table), ("lstm.0.w", t["decoder.lstm.weight_hh_l0"])]
    for l in range(1, LAYERS):
        w = np.concatenate([t[f"decoder.lstm.weight_ih_l{l}"], t[f"decoder.lstm.weight_hh_l{l}"]], axis=1)
        b = f64(f"decoder.lstm.bias_ih_l{l}") + f64(f"decoder.lstm.bias_hh_l{l}")
        out += [(f"lstm.{l}.w", w), (f"lstm.{l}.b", b[None, :])]
    out += [
        ("joint.enc.w", t["encoder_projector.weight"]),
        ("joint.enc.b", t["encoder_projector.bias"][None, :]),
        ("joint.pred.w", t["decoder.decoder_projector.weight"]),
        ("joint.pred.b", t["decoder.decoder_projector.bias"][None, :]),
        ("joint.out.w", t["joint.head.weight"]),
        ("joint.out.b", t["joint.head.bias"][None, :]),
    ]
    return [(n, np.ascontiguousarray(a, dtype="<f4")) for n, a in out]


def align(n: int) -> int:
    return (n + ALIGN - 1) // ALIGN * ALIGN


def pack(items: list[tuple[str, np.ndarray]], meta: bytes) -> bytes:
    table_end = HEADER + ENTRY * len(items)
    offsets, cur = [], align(table_end)
    for _, a in items:
        offsets.append(cur)
        cur = align(cur + a.nbytes)
    meta_off = cur
    total = meta_off + len(meta)
    buf = bytearray(total)
    struct.pack_into(
        "<8sIIIIIIIIIIQQ", buf, 0, MAGIC, VERSION, DTYPE_F32, VOCAB, BLANK, ENC, PRED, JOINT,
        LAYERS, len(items), ACT_RELU, meta_off, len(meta),
    )
    for i, ((name, a), off) in enumerate(zip(items, offsets)):
        raw = name.encode("ascii")
        assert len(raw) < 40
        rows, cols = a.shape
        struct.pack_into("<40sIIQQ", buf, HEADER + ENTRY * i, raw, rows, cols, off, a.nbytes)
        buf[off : off + a.nbytes] = a.tobytes()
    buf[meta_off:] = meta
    return bytes(buf)


# --- Core ML cross-check -------------------------------------------------------------------------


def coreml_blobs(path: Path) -> list[np.ndarray]:
    """FP16 blobs of a compiled Core ML `weights/weight.bin` (MIL blob storage v2), in file order."""
    data = path.read_bytes()
    count, version = struct.unpack_from("<II", data, 0)
    if version != 2:
        sys.exit(f"{path}: blob storage version {version}")
    out, off = [], 64
    for _ in range(count):
        sentinel, dtype, size, data_off = struct.unpack_from("<IIQQ", data, off)
        if sentinel != 0xDEADBEEF:
            sys.exit(f"{path}: bad blob sentinel at {off}")
        if dtype != 1:  # 1 = fp16 in MIL blob storage
            sys.exit(f"{path}: blob dtype {dtype} at {off}")
        out.append(np.frombuffer(data, dtype="<f2", count=size // 2, offset=data_off))
        off = (data_off + size + 63) // 64 * 64
    return out


def ulps16(ours: np.ndarray, theirs: np.ndarray) -> int:
    a = ours.astype(np.float16).view(np.int16).astype(np.int32)
    b = theirs.view(np.int16).astype(np.int32)
    return int(np.max(np.abs(a - b)))


def cross_check(t: dict[str, np.ndarray], coreml: Path) -> dict:
    """The Core ML split models are coremltools FP16 casts of the same weights. Equality after
    the MIL `lstm` gate permutation (i, f, o, z) proves our names, layout and gate order."""
    dec = coreml_blobs(coreml / "decoder.weight.bin")
    joint = coreml_blobs(coreml / "joint.weight.bin")
    if len(dec) != 1 + 3 * LAYERS or len(joint) != 6:
        sys.exit(f"unexpected Core ML blob counts {len(dec)}, {len(joint)}")
    h = PRED
    to_mil = np.concatenate([np.arange(0, 2 * h), np.arange(3 * h, 4 * h), np.arange(2 * h, 3 * h)])
    report: dict[str, int] = {}

    def check(name: str, ours: np.ndarray, theirs: np.ndarray, max_ulps: int) -> None:
        theirs = theirs.reshape(ours.shape)
        u = ulps16(ours, theirs)
        report[name] = u
        if u > max_ulps:
            sys.exit(f"Core ML cross-check failed: {name} differs by {u} fp16 ulps")

    check("embed", t["decoder.embedding.weight"], dec[0], 0)
    for l in range(LAYERS):
        wi, wh = t[f"decoder.lstm.weight_ih_l{l}"], t[f"decoder.lstm.weight_hh_l{l}"]
        b = t[f"decoder.lstm.bias_ih_l{l}"] + t[f"decoder.lstm.bias_hh_l{l}"]
        # Wrong gate order must fail: the g and o blocks are distinct.
        if ulps16(wi, dec[1 + 3 * l].reshape(wi.shape)) == 0:
            sys.exit("Core ML LSTM weights match without the gate permutation; check the order")
        check(f"lstm.{l}.w_ih", wi[to_mil], dec[1 + 3 * l], 0)
        check(f"lstm.{l}.w_hh", wh[to_mil], dec[2 + 3 * l], 0)
        # The bias sum may round differently by one fp16 ulp.
        check(f"lstm.{l}.b", b[to_mil], dec[3 + 3 * l], 1)
    check("joint.enc.w", t["encoder_projector.weight"], joint[0], 0)
    check("joint.enc.b", t["encoder_projector.bias"], joint[1], 0)
    check("joint.pred.w", t["decoder.decoder_projector.weight"], joint[2], 0)
    check("joint.pred.b", t["decoder.decoder_projector.bias"], joint[3], 0)
    check("joint.out.w", t["joint.head.weight"], joint[4], 0)
    check("joint.out.b", t["joint.head.bias"], joint[5], 0)
    return report


# --- PyTorch golden ------------------------------------------------------------------------------

GOLDEN_TOKENS = [BLANK, 5, 131, 0, 999, 1023, 42, 7, 512]


def golden(t: dict[str, np.ndarray]) -> dict:
    """Steps through PyTorch's own modules (NeMo's eval-mode RNNTDecoder.predict + RNNTJoint):
    embedding -> nn.LSTM(2 layers) -> pred_out; joint = Linear(enc) + Linear(pred) -> ReLU ->
    Linear. Token 0 is the blank prime from a zero state. Runs in float64 on the FP32 weights,
    so the golden is the exact result and the Rust test measures only its own FP32 rounding."""
    import torch

    torch.manual_seed(0)
    with torch.no_grad():
        embed = torch.nn.Embedding(VOCAB + 1, PRED, padding_idx=BLANK)
        lstm = torch.nn.LSTM(PRED, PRED, num_layers=LAYERS)
        enc = torch.nn.Linear(ENC, JOINT)
        pred = torch.nn.Linear(PRED, JOINT)
        out = torch.nn.Linear(JOINT, VOCAB + 1)
        embed.weight.copy_(torch.from_numpy(t["decoder.embedding.weight"]))
        for l in range(LAYERS):
            for k in ("weight_ih", "weight_hh", "bias_ih", "bias_hh"):
                getattr(lstm, f"{k}_l{l}").copy_(torch.from_numpy(t[f"decoder.lstm.{k}_l{l}"]))
        enc.weight.copy_(torch.from_numpy(t["encoder_projector.weight"]))
        enc.bias.copy_(torch.from_numpy(t["encoder_projector.bias"]))
        pred.weight.copy_(torch.from_numpy(t["decoder.decoder_projector.weight"]))
        pred.bias.copy_(torch.from_numpy(t["decoder.decoder_projector.bias"]))
        out.weight.copy_(torch.from_numpy(t["joint.head.weight"]))
        out.bias.copy_(torch.from_numpy(t["joint.head.bias"]))
        for m in (embed, lstm, enc, pred, out):
            m.double()

        rng = np.random.default_rng(0)
        h = torch.zeros(LAYERS, 1, PRED, dtype=torch.float64)
        c = torch.zeros(LAYERS, 1, PRED, dtype=torch.float64)
        steps = []
        for tok in GOLDEN_TOKENS:
            x = embed(torch.tensor([[tok]]))  # [1, 1, H] as [T, B, H]
            y, (h, c) = lstm(x, (h, c))
            g = y[0, 0]
            e = torch.from_numpy(rng.standard_normal(ENC).astype(np.float32).astype(np.float64))
            logits = out(torch.relu(enc(e) + pred(g)))
            steps.append(
                {
                    "token": tok,
                    "pred_out": g.tolist(),
                    "h": h.reshape(-1).tolist(),
                    "c": c.reshape(-1).tolist(),
                    "enc": e.tolist(),
                    "logits": logits.tolist(),
                }
            )
    return {"source": f"{REPO}@{COMMIT}", "torch": torch.__version__, "steps": steps}


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--out", type=Path, required=True)
    p.add_argument("--cache", type=Path, default=Path.home() / ".cache/parliq-convert/nemotron-en-ebe59e5a8171")
    p.add_argument("--coreml-weights", type=Path)
    p.add_argument("--golden", type=Path)
    a = p.parse_args()

    t = load_upstream(fetch(a.cache))
    if a.coreml_weights:
        report = cross_check(t, a.coreml_weights)
        print(f"Core ML FP16 cross-check passed (max fp16 ulps per tensor): {report}", file=sys.stderr)
    meta = json.dumps(
        {
            "converter": CONVERTER,
            "source_repo": REPO,
            "source_commit": COMMIT,
            "source_file": FILE,
            "source_sha256": SHA256,
            "gate_order": "i,f,g,o",
            "joint_activation": "relu",
        },
        sort_keys=True,
        separators=(",", ":"),
    ).encode()
    blob = pack(tensors(t), meta)
    a.out.write_bytes(blob)
    print(f"{a.out}: {len(blob)} bytes, sha256 {hashlib.sha256(blob).hexdigest()}", file=sys.stderr)
    if a.golden:
        a.golden.write_text(json.dumps(golden(t)))
        print(f"{a.golden}: written", file=sys.stderr)


if __name__ == "__main__":
    main()
