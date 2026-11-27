# Bench `coreml-vs-ort` · 1795743257-coreml-vs-ort-mini-m4

Measured on **mini-m4** (Apple M4, 10 logical CPUs, Darwin 27.2.0 aarch64), git `nogit`. Replay `offline`, timing `Background`, 3 pass(es), scorer `parliq-labs-metrics/1`.

> Numbers from mini-m4 only. They are not M1 Pro budgets (10-performance.md): every budget is measured on the MacBook Pro M1 Pro. Energy rows are rusage attribution of the worker process only (S6): process-billed energy where macOS reports it, CPU time everywhere; SoC energy needs the `powermetrics` calibration.

## nemotron-en-v2-1120ms (`coreml-nemotron-en-v2`, coreml-ane)

model sha `34bff8d1ed923f98567bf43f6ed02e1a5514638f543ccb38856aa570b8466ce7` · runtime Core ML (ANE encoder, Core ML split decoder) · worker pid(s) 17994 · QoS background · cleanup `light` · status **completed**

| metric | value | n |
|---|---|---|
| takes × passes | 12 |  |
| audio s | 80.7 |  |
| WER-raw | 0.00% | 9/12 |
| CER | 0.00% | 9/12 |
| CWER | 0.00% | 9/12 |
| NER score | 99.63% | 9/12 |
| NER penalty raw / clean / Δ | 0.75 / 0.75 / +0.00 | 9/12 |
| negation errors | 0 |  |
| number errors | 0 |  |
| term recall | — |  |
| false term insertions | 0 |  |
| first-word recall warm / cold (rapid-start) | — / — | 0/12 / 0/12 |
| first-word recall, all takes (diagnostic) | 100.00% | 9/12 |
| cleanup first-word deletions | 0 |  |
| held takes | 0.00% | 12/12 |
| held patch rate | 0.00% | 18 patches |
| cleanup p95 | 3.02 ms | 12/12 |
| sim key-up → text p50 / p95 / max | 40.5 / 89.7 / 89.7 ms | 12/12 |
| RTF median (RTFx) | 0.049 (20.4×) | 12/12 |
| fallback rate | 0.00% | 12/12 |
| cold load + prewarm | 444 ms |  |
| peak footprint | 76 MiB |  |
| process-billed energy (rusage, not SoC) | 3281 mJ/min | rusage window |
| worker CPU per audio minute (rusage) | 1.45 s | rusage window |
| worker CPU utilisation (rusage) | 50 % of a core |  |
| SoC energy raw / net (powermetrics) | — / — J/min |  |

| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |
|---|---|---|---|---|---|---|---|---|---|---|
| fillers | 0 | 2.61 | 41.7 | 0.060 | — | — | — | — | 0/4 | So I think we should ship it on Friday. |
| hello | 0 | 0.96 | 87.5 | 0.095 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| librispeech-0 | 0 | 6.62 | 42.9 | 0.052 | 0.0% (0S 0D 0I / 18) | 0.00% | 100.00% | kept | 0/1 | After early nightfall, the yellow lamps would light up here and there the squalid quarter of the brothels. |
| librispeech-1 | 0 | 16.71 | 41.7 | 0.044 | 0.0% (0S 0D 0I / 48) | — | 100.00% | kept | 0/1 | God, as a direct consequence of the sin which man thus punished, had given her a lovely child whose place was on that same dishonoured bosom to connect her parent for ever with the race and descent of mortals, and to be finally a blessed soul in heaven. |
| fillers | 1 | 2.61 | 40.5 | 0.055 | — | — | — | — | 0/4 | So I think we should ship it on Friday. |
| hello | 1 | 0.96 | 89.7 | 0.097 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| librispeech-0 | 1 | 6.62 | 39.5 | 0.049 | 0.0% (0S 0D 0I / 18) | 0.00% | 100.00% | kept | 0/1 | After early nightfall, the yellow lamps would light up here and there the squalid quarter of the brothels. |
| librispeech-1 | 1 | 16.71 | 43.0 | 0.049 | 0.0% (0S 0D 0I / 48) | — | 100.00% | kept | 0/1 | God, as a direct consequence of the sin which man thus punished, had given her a lovely child whose place was on that same dishonoured bosom to connect her parent for ever with the race and descent of mortals, and to be finally a blessed soul in heaven. |
| fillers | 2 | 2.61 | 17.6 | 0.046 | — | — | — | — | 0/4 | So I think we should ship it on Friday. |
| hello | 2 | 0.96 | 37.1 | 0.040 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| librispeech-0 | 2 | 6.62 | 23.9 | 0.028 | 0.0% (0S 0D 0I / 18) | 0.00% | 100.00% | kept | 0/1 | After early nightfall, the yellow lamps would light up here and there the squalid quarter of the brothels. |
| librispeech-1 | 2 | 16.71 | 18.9 | 0.041 | 0.0% (0S 0D 0I / 48) | — | 100.00% | kept | 0/1 | God, as a direct consequence of the sin which man thus punished, had given her a lovely child whose place was on that same dishonoured bosom to connect her parent for ever with the race and descent of mortals, and to be finally a blessed soul in heaven. |

## nemotron-en-ort-1120ms-int8 (`ort-nemotron-en-sherpa`, ort)

model sha `b428200e06ba18f66f8e8cfaa6d102bd62f2cb8560398ec9706d0e31b1516168` · runtime ONNX Runtime 1.31.0 (402979a), CPU EP · worker pid(s) 18036 · QoS background · cleanup `light` · status **completed**

| metric | value | n |
|---|---|---|
| takes × passes | 12 |  |
| audio s | 80.7 |  |
| WER-raw | 0.00% | 9/12 |
| CER | 0.00% | 9/12 |
| CWER | 0.00% | 9/12 |
| NER score | 99.63% | 9/12 |
| NER penalty raw / clean / Δ | 0.75 / 0.75 / +0.00 | 9/12 |
| negation errors | 0 |  |
| number errors | 0 |  |
| term recall | — |  |
| false term insertions | 0 |  |
| first-word recall warm / cold (rapid-start) | — / — | 0/12 / 0/12 |
| first-word recall, all takes (diagnostic) | 100.00% | 9/12 |
| cleanup first-word deletions | 0 |  |
| held takes | 0.00% | 12/12 |
| held patch rate | 0.00% | 18 patches |
| cleanup p95 | 2.16 ms | 12/12 |
| sim key-up → text p50 / p95 / max | 124.1 / 2951.4 / 2951.4 ms | 12/12 |
| RTF median (RTFx) | 0.127 (7.9×) | 12/12 |
| fallback rate | 0.00% | 12/12 |
| cold load + prewarm | 4964 ms |  |
| peak footprint | 977 MiB |  |
| process-billed energy (rusage, not SoC) | 128121 mJ/min | rusage window |
| worker CPU per audio minute (rusage) | 13.27 s | rusage window |
| worker CPU utilisation (rusage) | 87 % of a core |  |
| SoC energy raw / net (powermetrics) | — / — J/min |  |

| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |
|---|---|---|---|---|---|---|---|---|---|---|
| fillers | 0 | 2.61 | 72.8 | 0.086 | — | — | — | — | 0/4 | So I think we should ship it on Friday. |
| hello | 0 | 0.96 | 147.2 | 0.154 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| librispeech-0 | 0 | 6.62 | 74.3 | 0.079 | 0.0% (0S 0D 0I / 18) | 0.00% | 100.00% | kept | 0/1 | After early nightfall, the yellow lamps would light up here and there the squalid quarter of the brothels. |
| librispeech-1 | 0 | 16.71 | 71.7 | 0.072 | 0.0% (0S 0D 0I / 48) | — | 100.00% | kept | 0/1 | God, as a direct consequence of the sin which man thus punished, had given her a lovely child whose place was on that same dishonoured bosom to connect her parent for ever with the race and descent of mortals, and to be finally a blessed soul in heaven. |
| fillers | 1 | 2.61 | 72.8 | 0.086 | — | — | — | — | 0/4 | So I think we should ship it on Friday. |
| hello | 1 | 0.96 | 146.1 | 0.153 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| librispeech-0 | 1 | 6.62 | 72.3 | 0.078 | 0.0% (0S 0D 0I / 18) | 0.00% | 100.00% | kept | 0/1 | After early nightfall, the yellow lamps would light up here and there the squalid quarter of the brothels. |
| librispeech-1 | 1 | 16.71 | 2014.3 | 0.583 | 0.0% (0S 0D 0I / 48) | — | 100.00% | kept | 0/1 | God, as a direct consequence of the sin which man thus punished, had given her a lovely child whose place was on that same dishonoured bosom to connect her parent for ever with the race and descent of mortals, and to be finally a blessed soul in heaven. |
| fillers | 2 | 2.61 | 361.4 | 0.619 | — | — | — | — | 0/4 | So I think we should ship it on Friday. |
| hello | 2 | 0.96 | 2951.4 | 3.080 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| librispeech-0 | 2 | 6.62 | 125.5 | 0.132 | 0.0% (0S 0D 0I / 18) | 0.00% | 100.00% | kept | 0/1 | After early nightfall, the yellow lamps would light up here and there the squalid quarter of the brothels. |
| librispeech-1 | 2 | 16.71 | 124.1 | 0.123 | 0.0% (0S 0D 0I / 48) | — | 100.00% | kept | 0/1 | God, as a direct consequence of the sin which man thus punished, had given her a lovely child whose place was on that same dishonoured bosom to connect her parent for ever with the race and descent of mortals, and to be finally a blessed soul in heaven. |
