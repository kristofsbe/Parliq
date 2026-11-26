# tools/convert

Dev-time model conversion (04 §3.4). Python lives here only; nothing in this folder ships, and
no weights are committed (the upstream licence is the NVIDIA Open Model License).

## Setup

```sh
cd tools/convert
uv venv --python 3.12 .venv
uv pip install --python .venv/bin/python -r requirements.txt \
    --index-url https://download.pytorch.org/whl/cpu --extra-index-url https://pypi.org/simple
```

## `decoder_bin.py`: Nemotron EN predictor + joint → `decoder.parliq-bin` (S2b)

```sh
cache=~/.cache/parliq-convert/nemotron-en-ebe59e5a8171
mkdir -p "$cache/coreml"   # optional cross-check input, from the S1 fetch on mini-m4:
scp mini-m4:parliq-models/nemotron-en/nemotron_coreml_1120ms/decoder.mlmodelc/weights/weight.bin "$cache/coreml/decoder.weight.bin"
scp mini-m4:parliq-models/nemotron-en/nemotron_coreml_1120ms/joint.mlmodelc/weights/weight.bin "$cache/coreml/joint.weight.bin"
.venv/bin/python -I decoder_bin.py --cache "$cache" --coreml-weights "$cache/coreml" \
    --out "$cache/decoder.parliq-bin" --golden "$cache/decoder-golden.json"
scp "$cache"/decoder.parliq-bin "$cache"/decoder-golden.json mini-m4:parliq-models/nemotron-en/
```

**Source (pinned).** `nvidia/nemotron-speech-streaming-en-0.6b` at commit
`ebe59e5a817142986528bbbee5dba8db7b38ed50`, file `model.safetensors` (2,472,413,604 bytes,
SHA-256 `bddd8a7300826efd19cf7e01f1c7db8402bed6786fc4c7739632894f69c71473`), from
`https://huggingface.co/nvidia/nemotron-speech-streaming-en-0.6b/resolve/ebe59e5a817142986528bbbee5dba8db7b38ed50/model.safetensors`.
The script downloads it into `--cache` if needed and refuses any other hash. The safetensors file
is the transformers port of the `.nemo` checkpoint in the same commit; the FP32 tensors map as
`decoder.embedding` → NeMo `decoder.prediction.embed`, `decoder.lstm.*` →
`decoder.prediction.dec_rnn.lstm.*`, `encoder_projector` → `joint.enc`,
`decoder.decoder_projector` → `joint.pred`, `joint.head` → `joint.joint_net.2`.

**Output (pinned).** `decoder.parliq-bin`, 37,061,190 bytes, SHA-256
`243128c744ab63c4cd9ef995c9927a0990b07c043359b827b6aa984372de2079`. The output is deterministic.

**Architecture checks.** The `.nemo`'s `model_config.yaml` says `RNNTDecoder` with
`normalization_mode: null`, `blank_as_pad: true`, `pred_hidden: 640`, `pred_rnn_layers: 2`
(plain `torch.nn.LSTM` in eval mode), and `RNNTJoint` with `activation: relu`,
`joint_hidden: 640`, `log_softmax: null`. The script then checks:

1. shapes, and that the blank embedding row is zero (so priming with blank equals NeMo's
   zero-input start; the blank row of `lstm.0.in` is then exactly the zero-input gate row);
2. with `--coreml-weights`: every tensor, cast to FP16, equals the FluidInference Core ML split
   models' weights (`decoder.mlmodelc`, `joint.mlmodelc`, S1 pinned) bit for bit, the LSTM ones
   only after permuting PyTorch's gate order `i, f, g, o` to MIL's `i, f, o, z` (and it fails
   without the permutation). This proves the name mapping, layout and gate order.
3. with `--golden`: steps PyTorch's own `nn.Embedding` / `nn.LSTM` / `nn.Linear` / ReLU in
   float64 over a fixed token sequence and random encoder frames and writes every state and
   logit vector. `cargo test -p parliq-decode -- --ignored` (with `PARLIQ_DECODER_DIR=$cache`)
   and the mini-m4 fixture test check the Rust runners against it.

### Format: `decoder.parliq-bin` v1

Little-endian. A 64-byte header, a table of 64-byte tensor entries, 64-byte-aligned FP32
row-major tensors, then a provenance JSON (converter, source repo, commit, file, SHA-256).

| Offset | Type | Field |
|---|---|---|
| 0 | `[u8; 8]` | magic `PQDECBIN` |
| 8 | u32 | version = 1 |
| 12 | u32 | dtype = 1 (f32) |
| 16 | u32 | `vocab_size` (non-blank pieces, 1024) |
| 20 | u32 | `blank_id` (1024, must equal `vocab_size`) |
| 24 | u32 | `enc_dim` (1024) |
| 28 | u32 | `pred_dim` (640: LSTM hidden = predictor output) |
| 32 | u32 | `joint_dim` (640) |
| 36 | u32 | `lstm_layers` (2) |
| 40 | u32 | tensor count |
| 44 | u32 | joint activation = 1 (ReLU) |
| 48 | u64 | provenance JSON offset |
| 56 | u64 | provenance JSON length |

Gate rows are in PyTorch order `i, f, g, o`. Layer 0's input is always an embedding row, so its
input half is a lookup: a step reads 19.7 MB of LSTM weights instead of 26.2 MB
(`bench/spikes/s2.json`). Tensor entry: `name: [u8; 40]` (ASCII, NUL-padded), `rows: u32`, `cols: u32`, `offset: u64`
(from file start), `bytes: u64` (= rows·cols·4).

| Tensor | Shape | Contents |
|---|---|---|
| `lstm.0.in` | [1025, 2560] | layer 0's input gates per token: `embed·W_ih0ᵀ + b_ih0 + b_hh0`, accumulated in float64, rounded once |
| `lstm.0.w` | [2560, 640] | `W_hh0` |
| `lstm.<l>.w` (l ≥ 1) | [2560, 1280] | `[W_ih \| W_hh]` |
| `lstm.<l>.b` (l ≥ 1) | [1, 2560] | `b_ih + b_hh` |
| `joint.enc.w`, `joint.enc.b` | [640, 1024], [1, 640] | encoder projection |
| `joint.pred.w`, `joint.pred.b` | [640, 640], [1, 640] | predictor projection |
| `joint.out.w`, `joint.out.b` | [1025, 640], [1, 1025] | output layer (blank last) |

`parliq_decode::DecoderWeights` loads it; `CpuDecoderRunner` (portable) and
`parliq_coreml::AccelerateDecoderRunner` (macOS) run it.
