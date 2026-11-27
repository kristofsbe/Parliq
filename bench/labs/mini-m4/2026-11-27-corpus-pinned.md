# Bench `corpus-pinned` · 1795743212-corpus-pinned-mini-m4

Measured on **mini-m4** (Apple M4, 10 logical CPUs, Darwin 27.2.0 aarch64), git `nogit`. Replay `offline`, timing `Background`, 1 pass(es), scorer `parliq-labs-metrics/1`.

> Numbers from mini-m4 only. They are not M1 Pro budgets (10-performance.md): every budget is measured on the MacBook Pro M1 Pro. Energy rows are rusage attribution of the worker process only (S6): process-billed energy where macOS reports it, CPU time everywhere; SoC energy needs the `powermetrics` calibration.

Corpus `pinned`, snapshot 01M8DA5RNSDBE4PS0377R17G80 (sha256 `04d6f5ef1f10545c47a3e3ab6aa498e434b75cd91b496f5d1237027ac05047a9`), 6 item(s), 10.8 s of audio.

## nemotron-en-v2-1120ms (`coreml-nemotron-en-v2`, coreml-ane)

model sha `34bff8d1ed923f98567bf43f6ed02e1a5514638f543ccb38856aa570b8466ce7` · runtime Core ML (ANE encoder, Core ML split decoder) · worker pid(s) 17495 · QoS background · cleanup `light` · status **completed**

| metric | value | n |
|---|---|---|
| takes × passes | 6 |  |
| audio s | 10.8 |  |
| WER-raw | 0.00% | 6/6 |
| CER | 0.00% | 6/6 |
| CWER | — | 6/6 |
| NER score | 100.00% | 6/6 |
| NER penalty raw / clean / Δ | 0.00 / 0.00 / +0.00 | 6/6 |
| negation errors | 0 |  |
| number errors | 0 |  |
| term recall | — |  |
| false term insertions | 0 |  |
| first-word recall warm / cold (rapid-start) | — / — | 0/6 / 0/6 |
| first-word recall, all takes (diagnostic) | 100.00% | 6/6 |
| cleanup first-word deletions | 0 |  |
| held takes | 0.00% | 6/6 |
| held patch rate | — | 0 patches |
| cleanup p95 | 0.45 ms | 6/6 |
| sim key-up → text p50 / p95 / max | 90.1 / 94.8 / 94.8 ms | 6/6 |
| RTF median (RTFx) | 0.076 (13.2×) | 6/6 |
| fallback rate | 0.00% | 6/6 |
| cold load + prewarm | 38154 ms |  |
| peak footprint | 82 MiB |  |
| process-billed energy (rusage, not SoC) | 4457 mJ/min | rusage window |
| worker CPU per audio minute (rusage) | 1.80 s | rusage window |
| worker CPU utilisation (rusage) | 35 % of a core |  |
| SoC energy raw / net (powermetrics) | — / — J/min |  |

| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |
|---|---|---|---|---|---|---|---|---|---|---|
| 01M8D9AMKPCKGVP2F53YJDJX3X | 0 | 1.80 | 90.1 | 0.076 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9AXZ9WR2MV4J461HE6JER | 0 | 1.80 | 90.5 | 0.075 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9B7AXPKN4XX4227S4NE7P | 0 | 1.80 | 94.8 | 0.077 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9BGPGXFVK0D2JA381BCC2 | 0 | 1.81 | 89.7 | 0.075 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9BT28ZFERJ7A6Z59AXARH | 0 | 1.79 | 90.1 | 0.106 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9C3DACH8DK1XFB5AWHQA5 | 0 | 1.80 | 94.0 | 0.075 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |

## nemotron-en-ort-1120ms-int8 (`ort-nemotron-en-sherpa`, ort)

model sha `b428200e06ba18f66f8e8cfaa6d102bd62f2cb8560398ec9706d0e31b1516168` · runtime ONNX Runtime 1.31.0 (402979a), CPU EP · worker pid(s) 17897 · QoS background · cleanup `light` · status **completed**

| metric | value | n |
|---|---|---|
| takes × passes | 6 |  |
| audio s | 10.8 |  |
| WER-raw | 0.00% | 6/6 |
| CER | 0.00% | 6/6 |
| CWER | — | 6/6 |
| NER score | 100.00% | 6/6 |
| NER penalty raw / clean / Δ | 0.00 / 0.00 / +0.00 | 6/6 |
| negation errors | 0 |  |
| number errors | 0 |  |
| term recall | — |  |
| false term insertions | 0 |  |
| first-word recall warm / cold (rapid-start) | — / — | 0/6 / 0/6 |
| first-word recall, all takes (diagnostic) | 100.00% | 6/6 |
| cleanup first-word deletions | 0 |  |
| held takes | 0.00% | 6/6 |
| held patch rate | — | 0 patches |
| cleanup p95 | 0.10 ms | 6/6 |
| sim key-up → text p50 / p95 / max | 154.6 / 244.5 / 244.5 ms | 6/6 |
| RTF median (RTFx) | 0.129 (7.8×) | 6/6 |
| fallback rate | 0.00% | 6/6 |
| cold load + prewarm | 3133 ms |  |
| peak footprint | 977 MiB |  |
| process-billed energy (rusage, not SoC) | 293776 mJ/min | rusage window |
| worker CPU per audio minute (rusage) | 21.34 s | rusage window |
| worker CPU utilisation (rusage) | 237 % of a core |  |
| SoC energy raw / net (powermetrics) | — / — J/min |  |

| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |
|---|---|---|---|---|---|---|---|---|---|---|
| 01M8D9AMKPCKGVP2F53YJDJX3X | 0 | 1.80 | 154.6 | 0.130 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9AXZ9WR2MV4J461HE6JER | 0 | 1.80 | 145.5 | 0.122 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9B7AXPKN4XX4227S4NE7P | 0 | 1.80 | 146.2 | 0.122 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9BGPGXFVK0D2JA381BCC2 | 0 | 1.81 | 158.0 | 0.128 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9BT28ZFERJ7A6Z59AXARH | 0 | 1.79 | 214.2 | 0.189 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
| 01M8D9C3DACH8DK1XFB5AWHQA5 | 0 | 1.80 | 244.5 | 0.196 | 0.0% (0S 0D 0I / 2) | — | 100.00% | kept | 0/0 | Hello world |
