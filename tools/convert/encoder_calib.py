#!/usr/bin/env python3
"""Input statistics for input-weighted palettization (macOS: runs Core ML).

  encoder_calib.py --src <encoder_int8_v2.mlmodelc> --preprocessor <preprocessor.mlmodelc>
      --weights 'REGEX' --out stats.npz a.wav b.wav ...

Rebuilds the shipped encoder (encoder_palettize.rebuild, FP16 weights equal to the INT8 ones
dequantized) with one extra output per matching `linear`/`conv` weight: the per-input-channel
sum of x^2 over the chunk. Streams each 16 kHz WAV through FluidInference's preprocessor and
the encoder in 1.12 s chunks with the 9-frame mel overlap and the caches carried (the S1
streaming protocol), and writes E[x_j^2] per weight to `stats.npz`. The statistics come from
the ANE, so the file is pinned by its SHA-256, not re-derived (README).
"""
import argparse
import sys
import tempfile
import wave
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parent))
import encoder_palettize as ep  # noqa: E402

CHUNK_MEL, PRE, TOTAL = 112, 9, 121
CHUNK_SAMPLES = CHUNK_MEL * 160


def read_wav(p):
    with wave.open(str(p)) as w:
        assert w.getframerate() == 16000 and w.getnchannels() == 1 and w.getsampwidth() == 2, p
        return np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16).astype(np.float32) / 32768


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--src", type=Path, required=True)
    ap.add_argument("--preprocessor", type=Path, required=True)
    ap.add_argument("--weights", default=r".*feed_forward.*")
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("wavs", nargs="+", type=Path)
    a = ap.parse_args()

    import coremltools as ct

    prog, _ = ep.rebuild((a.src / "model.mil").read_text(), ep.Blobs(a.src / "weights/weight.bin"),
                         instrument=a.weights)
    tmp = Path(tempfile.mkdtemp())
    enc = ct.convert(prog, convert_to="mlprogram", minimum_deployment_target=ct.target.macOS15,
                     compute_precision=ct.precision.FLOAT32, pass_pipeline=ct.PassPipeline.EMPTY,
                     compute_units=ct.ComputeUnit.CPU_AND_NE, package_dir=str(tmp / "calib.mlpackage"))
    pre = ct.models.CompiledMLModel(str(a.preprocessor), compute_units=ct.ComputeUnit.CPU_ONLY)
    sums, frames = {}, {}
    for n, p in enumerate(a.wavs):
        audio = read_wav(p)
        cc = np.zeros((1, 24, 70, 1024), np.float32)
        ct_ = np.zeros((1, 24, 1024, 8), np.float32)
        cl = np.zeros((1,), np.int32)
        mel_cache = None
        for off in range(0, len(audio), CHUNK_SAMPLES):
            chunk = audio[off:off + CHUNK_SAMPLES]
            chunk = np.pad(chunk, (0, CHUNK_SAMPLES - len(chunk))).reshape(1, -1)
            mel = pre.predict({"audio": chunk,
                               "audio_length": np.array([CHUNK_SAMPLES], np.int32)})["mel"]
            x = (np.concatenate([mel_cache, mel], axis=2) if mel_cache is not None
                 else np.pad(mel, ((0, 0), (0, 0), (PRE, 0))))
            x = np.pad(x, ((0, 0), (0, 0), (0, max(0, TOTAL - x.shape[2]))))[:, :, :TOTAL]
            mel_cache = mel[:, :, -PRE:]
            out = enc.predict({"mel": x.astype(np.float32), "mel_length": np.array([TOTAL], np.int32),
                               "cache_channel": cc, "cache_time": ct_, "cache_len": cl})
            cc, ct_, cl = out["cache_channel_out"], out["cache_time_out"], out["cache_len_out"]
            for k, v in out.items():
                if k.startswith("stat__"):
                    sums[k] = sums.get(k, 0) + v.astype(np.float64)
                    frames[k] = frames.get(k, 0) + 1
        if n % 20 == 0:
            print(f"{n + 1}/{len(a.wavs)} {p.name}", flush=True)
    stats = {k[len("stat__"):]: (v / frames[k]).astype(np.float32) for k, v in sums.items()}
    np.savez(a.out, **stats)
    print(f"wrote {a.out}: {len(stats)} weights")


if __name__ == "__main__":
    main()
