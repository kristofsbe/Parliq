# Encoder palettization sweep: ANE share vs WER (mini-m4, 2026-11-27, ADR-0XX)

**Question:** how many bits can the Nemotron EN encoder lose before accuracy moves? The agent's
footprint while dictating is mostly the encoder's ANE share (ADR-047). The int8 export gives a
572 MiB share and ~660 MiB in total, against the 475 MiB Active budget.

**Setup.**
- **Host:** mini-m4 (Apple M4, macOS 27.2, Xcode 27.2 `coremlcompiler` 3600.25.1), so the numbers are
  preliminary. The M1 Pro confirms them.
- **Encoders:** made by `tools/convert/encoder_palettize.py` from the pinned FluidInference INT8
  `encoder-v2/1120ms` export. The graph is the same op for op; only the weights are LUT-palettized
  (k-means, one LUT per group of output channels, iOS 18 `constexpr_lut_to_dense`).
- **Decoding:** `crates/parliq-coreml/examples/transcribe --stream`, which is the live path: one session,
  160 ms lead-in, 20 ms pushes, finalize. It uses the split Core ML decoder, as the agent does.
- **Audio:** all of LibriSpeech test-clean (2,620 utterances, 52,576 words) and test-other
  (2,939 utterances, 52,343 words) from openslr.org (`test-clean.tar.gz` SHA-256 `39fde525…`,
  `test-other.tar.gz` `d09c181b…`; the weighted rows calibrate on every 10th dev-clean file, `dev-clean.tar.gz` `76f87d09…`), converted to 16 kHz mono WAV with ffmpeg.
- **WER:** computed after lowercasing and stripping punctuation. Δ is the change from int8, with a
  95% paired bootstrap CI over utterances (1,000 resamples).
- **ANE share:** `neural` (`ri_neural_footprint`) right after load and prewarm, in a shell process.
  The agent bills the same share into `phys_footprint` (ADR-047).

| Encoder | Bits (FF / attn+conv), group | ANE share MiB | test-clean WER (Δ, CI) | test-other WER (Δ, CI) |
|---|---|---|---|---|
| **int8 (shipped)** | 8 / 8 per channel | 571.5 | 2.60% | 5.33% |
| all 6-bit | 6 / 6, g16 | 441.8 | 2.59% (−0.01, −0.05..+0.04) | not run |
| FF 4-bit, half (linear1) | 4+6 / 6, g16, weighted | 393.1 | 2.64% (−0.02..+0.10) | 5.42% (−0.02..+0.18) |
| FF 4-bit, half (linear2) | 6+4 / 6, g16, weighted | 393.6 | 2.63% (−0.03..+0.09) | 5.44% (+0.02..+0.20) |
| **FF 4-bit in layers 0–17 (`lut46`, the new model)** | 4 (6 in 18–23) / 6, g16 | **369.1** | **2.64% (−0.02..+0.11)** | **5.40% (−0.03..+0.16)** |
| same, input-weighted | as above | 369.1 | 2.62% (−0.03..+0.08) | 5.39% (−0.04..+0.15) |
| FF 4-bit in layers 6–23 | 4 (6 in 0–5) / 6, g16, weighted | ~369 | not run | 5.49% (+0.04..+0.27) |
| FF 4-bit | 4 / 6, g16 | 344.9 | 2.63% (−0.03..+0.11) | 5.58% (+0.12..+0.36) |
| FF 4-bit, weighted | 4 / 6, g16 | 344.9 | 2.64% (−0.02..+0.11) | 5.54% (+0.08..+0.32) |
| FF 4-bit, g4, weighted | 4 g4 / 6, g16 | 353.2 | 2.65% (−0.01..+0.11) | 5.54% (+0.10..+0.31) |
| FF 4-bit per channel | 4 g1 / 6, g16 | 386.1 | 2.63% (−0.03..+0.10) | 5.63% (+0.18..+0.40) |
| all 4-bit, g4, weighted | 4 / 4, g4 | ~311 | 2.74% (+0.07..+0.23) | 5.91% (+0.43..+0.72) |
| all 4-bit, g4 | 4 / 4, g4 | 310.6 | 2.76% (+0.08..+0.25) | 6.10% (+0.62..+0.91) |
| all 4-bit, g2 | 4 / 4, g2 | 325.2 | 2.69% (+0.02..+0.17) | 5.76% (+0.30..+0.56) |
| all 4-bit, g1 | 4 / 4, g1 | 354.1 | 2.70% (+0.02..+0.19) | 5.83% (+0.36..+0.63) |
| all 4-bit, g16 | 4 / 4, g16 | 299.6 | 3.41% (+0.68..+0.94) | not run |
| all 4-bit, g8, scikit-learn k-means | 4 / 4, g8 | 303.2 | 2.87% (+0.16..+0.38) | not run |
| all 4-bit, g16, scikit-learn k-means | 4 / 4, g16 | 299.6 | 4.61% (+1.77..+2.26) | not run |

Rows use optimal 1-D k-means (`kmeans1d`) unless they say scikit-learn. "Weighted" rows refine each
LUT with the input channels' E[x²] from 270 dev-clean clips (`tools/convert/encoder_calib.py`).
FF = the two feed-forward modules (69% of the encoder's weights); attn+conv = the attention
projections and the conv module's pointwise convolutions. The "FF 4-bit per channel" and all-4-bit
g1/g2/g4/g16 rows come from an earlier script version that also palettized the large biases, which
explains their extra MiB.

**Reading.** Accuracy holds as long as the attention and conv weights keep 6 bits, and the share
falls with every 4-bit FF layer. 4-bit FF everywhere costs a significant ~0.2 points on the noisy
set (test-clean stays within noise). Keeping the last six layers' FF at 6 bits brings test-other
back within noise (CI includes 0) for 24 MiB. Keeping the first six instead doesn't. Input weighting
helps a little (0.02–0.04 points) but needs an ANE-derived statistics file to reproduce, so the
pinned model doesn't use it.

**Placement** (`s1_probe describe`): the LUT exports prefer the ANE for 97.7% of ops (int8: 97.6%),
0 GPU ops, 99.99% of estimated cost on the ANE.
