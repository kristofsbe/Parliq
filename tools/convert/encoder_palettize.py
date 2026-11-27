#!/usr/bin/env python3
"""Nemotron EN encoder-v2 1120 ms → a palettized (LUT) Core ML encoder (ADR-104).

  encoder_palettize.py --src <encoder_int8_v2.mlmodelc> --out <Encoder.mlpackage>
      [--nbits 4] [--group-size 16] [--override REGEX=BITS[/GROUP] ...]

Reads FluidInference's shipped `encoder-v2/1120ms/encoder_int8_v2.mlmodelc` (S1 pins: the
script refuses other `model.mil` / `weight.bin` hashes), rebuilds its exact MIL graph with
coremltools' builder (so the encoder-v2 uncut-concat rewrite and every op stay as shipped),
dequantizes each INT8 per-channel weight to FP16, and palettizes the weights with optimal
1-D k-means (`kmeans1d`, deterministic) per grouped channel (iOS 18 / macOS 15 `constexpr_lut_to_dense`). The result is an
`.mlpackage`; compile it on a Mac with `xcrun coremlcompiler compile`. Activations stay FP16
(04's M1 Pro ANE rules: no W8A8, same shapes, same ops).

Runs on Linux (coremltools' converter and storage library only; nothing is loaded or
predicted here). README: tools/convert/README.md.
"""
import argparse
import hashlib
import json
import re
import sys
from pathlib import Path

import numpy as np

MIL_SHA = "717e23e469ef251f86dd353a5b0af802c0d18ca4a699639e2e090d81c0db1f56"
WEIGHT_SHA = "409df1105de0bed28e68e9d19babcb3885d8edc46bd3640efed64cfd5686f715"

TYPE = r"tensor<(\w+), \[([^\]]*)\]>"
FUNC = re.compile(r"^\s*func main<(\w+)>\((.*)\) \{$")
ARG = re.compile(TYPE + r" (\w+)")
OUTS = re.compile(r"^\s*\} -> \((.*)\);$")
# `tensor<..> a[, tensor<..> b] = op(args)[attrs];`
LINE = re.compile(r"^\s*((?:" + TYPE + r" \w+(?:, )?)+) = (\w+)\((.*?)\)\[(.*)\];$")
LHS = re.compile(TYPE + r" (\w+)")
NAME = re.compile(r'name = tensor<string, \[\]>\("([^"]*)"\)')
HEX = re.compile(r"-?0x[0-9a-fA-F.]+p[-+]?\d+|-?\binf\b|\bnan\b")
BLOB = re.compile(TYPE + r"\(BLOBFILE\(path = tensor<string, \[\]>\(\"[^\"]*\"\), "
                  r"offset = tensor<uint64, \[\]>\((\d+)\)\)\)")

DT = {"fp16": np.float16, "fp32": np.float32, "int32": np.int32, "bool": np.bool_,
      "int8": np.int8, "uint8": np.uint8}


def sha256(p):
    h = hashlib.sha256()
    with open(p, "rb") as f:
        while b := f.read(1 << 24):
            h.update(b)
    return h.hexdigest()


def shape_of(s):
    return [int(v) for v in s.split(", ")] if s.strip() else []


def literal(dt, shp, body):
    """`tensor<dt, [shp]>(body)` → numpy value (or str)."""
    if dt == "string":
        return json.loads(body)
    text = HEX.sub(lambda m: repr(float.fromhex(m[0])) if "0x" in m[0]
                   else {"inf": "1e999", "-inf": "-1e999", "nan": "NaN"}[m[0]], body)
    a = np.array(json.loads(text), dtype=DT[dt]).reshape(shp)
    # A rank-0 value as a NumPy scalar: some builder ops (split) misread 0-d arrays.
    return a[()] if not shp else a


class Blobs:
    def __init__(self, path):
        from coremltools.libmilstoragepython import _BlobStorageReader
        self.r = _BlobStorageReader(str(path))

    def read(self, dt, shp, off):
        f = {"int8": self.r.read_int8_data, "uint8": self.r.read_uint8_data,
             "fp16": self.r.read_fp16_data, "fp32": self.r.read_float_data}[dt]
        a = np.array(f(off))
        if dt == "fp16":
            a = a.view(np.float16)
        return a.reshape(shp)


def attr_value(attrs, key, blobs):
    """One `key = tensor<..>(...)` entry of an op's `[...]` attribute list."""
    m = re.search(key + r" = " + BLOB.pattern, attrs)
    if m:
        return blobs.read(m[1], shape_of(m[2]), int(m[3]))
    m = re.search(key + r" = " + TYPE + r"\((.*?)\)(?:, \w+ = |$)", attrs)
    if not m:
        raise ValueError(f"no {key} in {attrs[:200]}")
    return literal(m[1], shape_of(m[2]), m[3])


def split_args(s):
    """`a = x, b = (y, z)` → {a: 'x', b: ['y', 'z']} (vars only: the graph has no inline literals)."""
    out, depth, cur = {}, 0, ""
    parts = []
    for ch in s:
        depth += ch == "("
        depth -= ch == ")"
        if ch == "," and depth == 0:
            parts.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        parts.append(cur)
    for p in parts:
        k, v = (t.strip() for t in p.split(" = ", 1))
        out[k] = [x.strip() for x in v.strip("()").split(",")] if v.startswith("(") else v
    return out


def rebuild(mil_text, blobs, instrument=None):
    """The shipped program, op for op, as a coremltools MIL `Program` (macOS 15 opset).

    `instrument` (a regex on weight names): every `linear`/`conv` with such a weight also
    outputs `stat__<weight>`, the per-input-channel sum of squares of its input over the
    chunk's frames (FP32), for `encoder_calib.py`."""
    import coremltools as ct
    from coremltools.converters.mil.mil import Builder as mb, Function, Program, types

    lines = mil_text.split("\n")
    head = next(FUNC.match(l) for l in lines if FUNC.match(l))
    inputs = {}
    for dt, shp, name in ARG.findall(head[2]):
        tdt = {"fp32": types.fp32, "int32": types.int32, "fp16": types.fp16}[dt]
        inputs[name] = mb.placeholder(shape=shape_of(shp), dtype=tdt)
    stats = {"const": 0, "dequantized": 0, "ops": 0, "params": 0}
    with Function(inputs, opset_version=ct.target.macOS15) as f:
        env = dict(f.inputs)
        outputs = None
        extra = []
        for l in lines:
            if (o := OUTS.match(l)):
                outputs = [env[v.strip()] for v in o[1].split(",")]
                continue
            m = LINE.match(l)
            if not m:
                continue
            lhs, op, args, attrs = m[1], m[4], m[5], m[6]
            outs = LHS.findall(lhs)
            var = outs[0][2]
            if op == "const":
                bm = re.search(r"val = " + BLOB.pattern, attrs)
                if bm:
                    val = blobs.read(bm[1], shape_of(bm[2]), int(bm[3]))
                else:
                    vm = re.search(r"val = " + TYPE + r"\((.*)\)$", attrs)
                    val = literal(vm[1], shape_of(vm[2]), vm[3])
                env[var] = mb.const(val=val, name=var)
                stats["const"] += 1
            elif op == "constexpr_affine_dequantize":
                q = attr_value(attrs, "quantized_data", blobs).astype(np.float32)
                scale = attr_value(attrs, "scale", blobs).astype(np.float32)
                zp = attr_value(attrs, "zero_point", blobs).astype(np.float32)
                axis = int(attr_value(attrs, "axis", blobs))
                bshape = [1] * q.ndim
                bshape[axis] = -1
                w = (q - zp.reshape(bshape)) * scale.reshape(bshape)
                env[var] = mb.const(val=w.astype(np.float16), name=var)
                stats["dequantized"] += 1
                stats["params"] += w.size
            else:
                kw = {k: (tuple(env[x] for x in v) if isinstance(v, list) else env[v])
                      for k, v in split_args(args).items()}
                res = getattr(mb, op)(**kw, name=NAME.search(attrs)[1] if len(outs) > 1 else var)
                wname = split_args(args).get("weight")
                if (instrument and op in ("linear", "conv") and isinstance(wname, str)
                        and re.fullmatch(instrument, wname)):
                    x = mb.cast(x=kw["x"], dtype="fp32")
                    axes = [0, 1] if op == "linear" else [0, 2]
                    extra.append(mb.reduce_sum(x=mb.mul(x=x, y=x), axes=axes, keep_dims=False,
                                               name=f"stat__{wname}"))
                if len(outs) > 1:
                    for (_, _, n), r in zip(outs, res):
                        env[n] = r
                else:
                    env[var] = res
                stats["ops"] += 1
            # Shapes must match the shipped graph exactly.
            for (dt, shp, n) in outs:
                got = list(env[n].shape)
                if got != shape_of(shp):
                    raise ValueError(f"{n}: shape {got}, shipped {shp}")
        f.set_outputs(outputs + extra)
    prog = Program()
    prog.add_function("main", f)
    return prog, stats


WEIGHT = re.compile(r"module_.*_weight_to_fp16_quantized")


def lut_group(x, nbits, wt=None, iters=20):
    """Optimal 1-D k-means of one channel group's values (exact DP, so deterministic).

    With `wt` (each element's E[x_j^2], from `encoder_calib.py`), the optimal LUT is then
    refined by weighted Lloyd steps that minimise sum E[x_j^2] (w - lut(w))^2, the diagonal of
    the layer's output error, instead of the plain weight error."""
    import kmeans1d

    k = min(len(np.unique(x)), 1 << nbits)
    res = kmeans1d.cluster(x, k)
    c = np.asarray(res.centroids, dtype=np.float64)
    idx = np.asarray(res.clusters)
    if wt is not None and k > 1:
        for _ in range(iters):
            num = np.bincount(idx, weights=wt * x, minlength=k)
            den = np.bincount(idx, weights=wt, minlength=k)
            c = np.sort(np.where(den > 0, num / np.where(den > 0, den, 1), c))
            new = np.searchsorted((c[1:] + c[:-1]) / 2, x)
            if np.array_equal(new, idx):
                break
            idx = new
    lut = np.zeros(1 << nbits, dtype=np.float16)
    lut[:k] = c
    return lut, idx.astype(np.uint8)


def lut_weight(job):
    """Every group's (LUT, indices) of one weight, groups of `group` output channels (axis 0)."""
    name, w, nbits, group, imp = job
    out = []
    for g in np.split(w, w.shape[0] // group, axis=0):
        x = g.astype(np.float16).astype(np.float64).ravel()
        wt = None
        if imp is not None:
            # g is [group, C_in, *kernel]: each element is weighted by its input channel.
            wt = np.broadcast_to(imp.reshape((1, -1) + (1,) * (g.ndim - 2)), g.shape)
            wt = wt.ravel().astype(np.float64)
        out.append(lut_group(x, nbits, wt))
    return name, out


class Precomputed:
    """coremltools' `lut_function` for one weight: hands back the pool's results in order."""

    def __init__(self, groups):
        self.groups = iter(groups)

    def __call__(self, w):
        lut, idx = next(self.groups)
        if idx.size != w.size:
            raise ValueError("group order differs from the precomputed one")
        return lut, idx


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--nbits", type=int, default=4)
    ap.add_argument("--group-size", type=int, default=16)
    ap.add_argument("--override", action="append", default=[],
                    help="REGEX=BITS[/GROUP] on the weight const's name (e.g. "
                         "'.*feed_forward.*=4'); BITS 16 keeps FP16")
    ap.add_argument("--fp16", action="store_true", help="no palettization (graph control)")
    ap.add_argument("--workers", type=int, default=8)
    ap.add_argument("--calib", type=Path,
                    help="encoder_calib.py statistics: input-weighted LUTs for the weights it covers")
    a = ap.parse_args()

    import coremltools as ct
    import coremltools.optimize.coreml as cto

    for rel, want in (("model.mil", MIL_SHA), ("weights/weight.bin", WEIGHT_SHA)):
        got = sha256(a.src / rel)
        if got != want:
            sys.exit(f"{rel}: SHA-256 {got}, pinned {want}")
    prog, stats = rebuild((a.src / "model.mil").read_text(), Blobs(a.src / "weights/weight.bin"))
    print(f"rebuilt: {stats}", flush=True)
    model = ct.convert(prog, convert_to="mlprogram", minimum_deployment_target=ct.target.macOS15,
                       compute_precision=ct.precision.FLOAT32,
                       pass_pipeline=ct.PassPipeline.EMPTY, skip_model_load=True)
    if not a.fp16:
        from multiprocessing import Pool

        calib = dict(np.load(a.calib)) if a.calib else {}
        weights = {op.name: op.outputs[0].val for op in prog.functions["main"].operations
                   if op.op_type == "const" and WEIGHT.fullmatch(op.name)}
        plan = {n: (a.nbits, a.group_size) for n in weights}
        for ov in a.override:
            rx, spec = ov.rsplit("=", 1)
            bits, _, group = spec.partition("/")
            for n in weights:
                if re.fullmatch(rx, n):
                    plan[n] = (int(bits), int(group or a.group_size))
        jobs = [(n, weights[n], b, g, calib.get(n)) for n, (b, g) in plan.items() if b < 16]
        with Pool(a.workers) as pool:
            done = dict(pool.imap_unordered(lut_weight, jobs, chunksize=1))
        names = {
            n: cto.OpPalettizerConfig(mode="custom", lut_function=Precomputed(done[n]),
                                      granularity="per_grouped_channel", group_size=g,
                                      channel_axis=0)
            for n, (b, g) in plan.items() if b < 16
        }
        print(f"palettized {len(names)} weights, {sum(n in calib for n in names)} input-weighted",
              flush=True)
        config = cto.OptimizationConfig(global_config=None, op_name_configs=names)
        model = cto.palettize_weights(model, config)
    model.short_description = (
        f"Nemotron EN 0.6B encoder-v2 1120 ms (FluidInference 0651794), "
        + ("FP16 rebuild" if a.fp16 else
           f"k-means LUT {a.nbits}-bit per {a.group_size} channels, overrides {a.override}"
           + (f", input-weighted by {a.calib.name} (SHA-256 {sha256(a.calib)[:12]})"
              if a.calib else "")))
    # Reproducible bytes: coremltools stamps the conversion date, and coremlc writes these keys
    # to metadata.json in no fixed order. The description above says what made the file.
    for k in list(model.user_defined_metadata.keys()):
        del model.user_defined_metadata[k]
    model.save(str(a.out))
    # The spec's protobuf maps serialize in no fixed order, and coremlcompiler stamps a hash of
    # the bytes into analytics/coremldata.bin: write them back in canonical order.
    from coremltools.proto import Model_pb2

    spec_path = a.out / "Data/com.apple.CoreML/model.mlmodel"
    spec = Model_pb2.Model()
    spec.ParseFromString(spec_path.read_bytes())
    spec_path.write_bytes(spec.SerializeToString(deterministic=True))
    print(f"saved {a.out}")


if __name__ == "__main__":
    main()
