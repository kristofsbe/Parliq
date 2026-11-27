# Bench `encoder-ab` · 1795816645-encoder-ab-mini-m4

Measured on **mini-m4** (Apple M4, 10 logical CPUs, Darwin 27.2.0 aarch64), git `nogit`. Replay `offline`, timing `Background`, 1 pass(es), scorer `parliq-labs-metrics/1`.

> Numbers from mini-m4 only. They are not M1 Pro budgets (10-performance.md): every budget is measured on the MacBook Pro M1 Pro. Energy rows are rusage attribution of the worker process only (S6): process-billed energy where macOS reports it, CPU time everywhere; SoC energy needs the `powermetrics` calibration.

## nemotron-en-v2-1120ms (`coreml-nemotron-en-v2`, coreml-ane)

model sha `34bff8d1ed923f98567bf43f6ed02e1a5514638f543ccb38856aa570b8466ce7` · runtime Core ML (ANE encoder, Core ML split decoder) · worker pid(s) 13131 · QoS background · cleanup `off` · status **completed**

| metric | value | n |
|---|---|---|
| takes × passes | 84 |  |
| audio s | 204.1 |  |
| WER-raw | 7.94% | 81/84 |
| CER | 3.72% | 81/84 |
| CWER | 54.93% | 81/84 |
| NER score | 89.23% | 81/84 |
| NER penalty raw / clean / Δ | 63.75 / 63.75 / +0.00 | 81/84 |
| negation errors | 0 |  |
| number errors | 2 |  |
| term recall | 13.89% |  |
| false term insertions | 0 |  |
| first-word recall warm / cold (rapid-start) | — / — | 0/84 / 0/84 |
| first-word recall, all takes (diagnostic) | 87.65% | 81/84 |
| cleanup first-word deletions | 0 |  |
| held takes | — | 0/84 |
| held patch rate | — | 0 patches |
| cleanup p95 | — ms | 0/84 |
| sim key-up → text p50 / p95 / max | 46.3 / 98.8 / 118.0 ms | 84/84 |
| RTF median (RTFx) | 0.066 (15.1×) | 84/84 |
| fallback rate | 0.00% | 84/84 |
| cold load + prewarm | 30931 ms |  |
| peak footprint | 80 MiB |  |
| process-billed energy (rusage, not SoC) | 2774 mJ/min | rusage window |
| worker CPU per audio minute (rusage) | 1.86 s | rusage window |
| worker CPU utilisation (rusage) | 43 % of a core |  |
| SoC energy raw / net (powermetrics) | — / — J/min |  |

| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |
|---|---|---|---|---|---|---|---|---|---|---|
| fillers | 0 | 2.61 | 43.2 | 0.058 | — | — | — | — | 0/0 | Um so I think we should uh ship it on Friday |
| hello | 0 | 0.96 | 89.0 | 0.095 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| vocab-control | 0 | 2.44 | 44.3 | 0.062 | — | — | — | — | 0/0 | Our ghost story kept the kids awake |
| vocabulary | 0 | 2.95 | 87.6 | 0.066 | — | — | — | — | 0/0 | Open a new tab in Ghosty and run the tests |
| t01 | 0 | 2.17 | 33.2 | 0.042 | 25.0% (2S 0D 0I / 8) | 100.00% | 78.12% | kept | 0/0 | I pushed the new parlick bill this morning |
| t02 | 0 | 2.69 | 20.1 | 0.034 | 25.0% (2S 0D 0I / 8) | 100.00% | 78.12% | **lost** | 0/0 | Parliament pastes the text into the focus app |
| t03 | 0 | 2.69 | 46.7 | 0.043 | 22.2% (2S 0D 0I / 9) | 100.00% | 75.00% | kept | 0/0 | Can you open Pali can check the history tab |
| t04 | 0 | 3.12 | 92.2 | 0.062 | 33.3% (2S 0D 1I / 9) | 100.00% | 72.22% | kept | 0/0 | My desktop runs a mucky on an old risen box |
| t05 | 0 | 2.61 | 64.6 | 0.066 | 12.5% (1S 0D 0I / 8) | 100.00% | 84.38% | kept | 0/0 | The Amarqui theme switched to a darker palette |
| t06 | 0 | 2.42 | 45.6 | 0.064 | 16.7% (1S 0D 0I / 6) | 100.00% | 79.17% | **lost** | 0/0 | Hipperland crashed again after the update |
| t07 | 0 | 2.91 | 97.4 | 0.071 | 11.1% (1S 0D 0I / 9) | 100.00% | 86.11% | kept | 0/0 | I moved the window rules into the Hipprand config |
| t08 | 0 | 2.73 | 46.3 | 0.058 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | Glaido was the first dictation app I tried |
| t09 | 0 | 2.59 | 42.7 | 0.058 | 28.6% (2S 0D 0I / 7) | 100.00% | 67.86% | kept | 0/0 | Ask Leto and Pollock the same question |
| t10 | 0 | 2.79 | 48.9 | 0.055 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | The editor is built on GPUI these days |
| t11 | 0 | 2.39 | 41.1 | 0.061 | 33.3% (1S 0D 1I / 6) | 200.00% | 62.50% | kept | 0/0 | We dropped GPU I for the overlay |
| t12 | 0 | 2.94 | 98.8 | 0.077 | 20.0% (1S 0D 1I / 10) | 300.00% | 67.50% | kept | 0/0 | I left a comment in T three code about the thread |
| t13 | 0 | 3.19 | 93.7 | 0.061 | 22.2% (1S 0D 1I / 9) | 66.67% | 69.44% | **lost** | 0/0 | T three code shows every agent thread in one window |
| t14 | 0 | 2.73 | 46.8 | 0.055 | 28.6% (2S 0D 0I / 7) | 100.00% | 71.43% | kept | 0/0 | Please send the invoice to Christoph Shocket |
| t15 | 0 | 2.35 | 40.8 | 0.063 | 16.7% (1S 0D 0I / 6) | 100.00% | 79.17% | kept | 0/0 | Mister Shockard signed the lease yesterday |
| t16 | 0 | 2.54 | 44.7 | 0.059 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | **lost** | 0/0 | Christoph will review the pull request tonight |
| t17 | 0 | 2.46 | 41.8 | 0.060 | 14.3% (1S 0D 0I / 7) | 100.00% | 82.14% | **lost** | 0/0 | Nematron runs on the neural engine now |
| t18 | 0 | 3.23 | 41.3 | 0.061 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | kept | 0/0 | The nematron encoder takes about ninety milliseconds |
| t19 | 0 | 2.95 | 90.9 | 0.067 | 10.0% (1S 0D 0I / 10) | 100.00% | 87.50% | kept | 0/0 | Open a new tab in Ghosty and run the tests |
| t20 | 0 | 2.47 | 42.6 | 0.060 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | **lost** | 0/0 | Gosti renders the terminal on the GPU |
| t21 | 0 | 2.53 | 49.0 | 0.059 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The mini is only reachable over tailscale |
| t22 | 0 | 2.63 | 42.5 | 0.056 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Tailscale gave the laptop a new address |
| t23 | 0 | 2.60 | 50.3 | 0.060 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Omakub sets up a fresh Ubuntu machine |
| t24 | 0 | 2.73 | 51.5 | 0.059 | 42.9% (3S 0D 0I / 7) | 100.00% | 60.71% | kept | 0/0 | I compare Dhammakab and Amaki last week |
| t25 | 0 | 2.11 | 45.2 | 0.077 | 14.3% (1S 0D 0I / 7) | 33.33% | 82.14% | **lost** | 0/0 | Harleck should never lose the first word |
| t26 | 0 | 2.54 | 51.0 | 0.065 | 25.0% (2S 0D 0I / 8) | 66.67% | 71.88% | **lost** | 0/0 | Hipperland and Gosti both need the new config |
| t27 | 0 | 2.56 | 46.7 | 0.062 | 40.0% (2S 0D 0I / 5) | 66.67% | 55.00% | **lost** | 0/0 | Christoph prefers Nematron for English |
| t28 | 0 | 2.72 | 56.2 | 0.059 | 33.3% (2S 0D 0I / 6) | 100.00% | 58.33% | **lost** | 0/0 | GLADO costs money Parleg is free |
| t29 | 0 | 3.43 | 45.4 | 0.060 | 50.0% (4S 0D 0I / 8) | 100.00% | 59.38% | kept | 0/0 | Restart tail scale before USSH into the mini |
| t30 | 0 | 2.92 | 114.2 | 0.075 | 25.0% (2S 0D 0I / 8) | 50.00% | 75.00% | kept | 0/0 | We tested GPU ion rune side by side |
| f01 | 0 | 1.91 | 97.6 | 0.080 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | I parked the car near the library |
| f02 | 0 | 2.17 | 43.7 | 0.070 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The park was closed for the holiday |
| f03 | 0 | 2.09 | 43.6 | 0.076 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | Let's meet at the coffee shop at noon |
| f04 | 0 | 2.22 | 43.7 | 0.070 | 0.0% (0S 0D 0I / 6) | 0.00% | 95.83% | kept | 0/0 | Christopher sent the report on Friday |
| f05 | 0 | 2.57 | 46.6 | 0.063 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The hyperactive puppy ran across the lawn |
| f06 | 0 | 2.44 | 67.3 | 0.074 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Our ghost story kept the kids awake |
| f07 | 0 | 2.68 | 49.8 | 0.059 | 11.1% (1S 0D 0I / 9) | — | 91.67% | kept | 0/0 | The tale of the comet was visible last night |
| f08 | 0 | 2.38 | 47.1 | 0.067 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | Please scale the image down to half size |
| f09 | 0 | 2.54 | 48.3 | 0.062 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | I glided across the ice without falling |
| f10 | 0 | 2.23 | 43.3 | 0.070 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | We need more memory on the build server |
| f11 | 0 | 2.40 | 45.4 | 0.066 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The marketing team approved the new logo |
| f12 | 0 | 2.39 | 43.5 | 0.065 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Turn left at the second traffic light |
| f13 | 0 | 2.54 | 47.5 | 0.069 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | My sister moved to Amsterdam last year |
| f14 | 0 | 2.44 | 44.5 | 0.064 | 0.0% (0S 0D 0I / 9) | 0.00% | 97.22% | kept | 0/0 | Can you send me the slides before the meeting |
| f15 | 0 | 2.67 | 49.9 | 0.062 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | The weather forecast says it will rain tomorrow |
| f16 | 0 | 2.19 | 43.5 | 0.071 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | I forgot my umbrella at the office |
| f17 | 0 | 2.53 | 44.7 | 0.063 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The code review took longer than expected |
| f18 | 0 | 1.91 | 98.8 | 0.080 | 0.0% (0S 0D 0I / 6) | 0.00% | 95.83% | kept | 0/0 | Three people joined the call late |
| f19 | 0 | 1.99 | 118.0 | 0.088 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | Let's grab lunch after the demo |
| f20 | 0 | 2.63 | 48.7 | 0.062 | 0.0% (0S 0D 0I / 10) | — | 97.50% | kept | 0/0 | The printer on the second floor is out of paper |
| f21 | 0 | 2.04 | 101.8 | 0.076 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | She played the cello at the concert |
| f22 | 0 | 2.12 | 43.2 | 0.072 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | We should ship the update on Monday |
| f23 | 0 | 2.31 | 43.8 | 0.070 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The neural network learned the pattern quickly |
| f24 | 0 | 2.07 | 97.1 | 0.076 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | Write a short note to thank the host |
| f25 | 0 | 2.29 | 43.1 | 0.077 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The train was delayed by twenty minutes |
| f26 | 0 | 2.79 | 49.4 | 0.059 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | My laptop battery lasts about six hours |
| f27 | 0 | 2.27 | 43.0 | 0.069 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The landlord fixed the heater this week |
| f28 | 0 | 1.73 | 52.7 | 0.066 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Please lock the door when you leave |
| f29 | 0 | 1.99 | 97.9 | 0.079 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | The parlor smelled like fresh bread |
| f30 | 0 | 2.29 | 43.0 | 0.068 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | I bought a new pair of running shoes |
| f31 | 0 | 2.31 | 48.3 | 0.070 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The terminal window froze during the build |
| f32 | 0 | 2.14 | 43.5 | 0.074 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Our team won the trivia night again |
| f33 | 0 | 1.99 | 100.1 | 0.077 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The kitten chased a ball of yarn |
| f34 | 0 | 2.16 | 43.5 | 0.074 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | He cooked pasta with garlic and lemon |
| f35 | 0 | 2.24 | 43.4 | 0.069 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Send the contract to the legal team |
| f36 | 0 | 2.27 | 43.1 | 0.069 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The museum opens at nine on weekends |
| f37 | 0 | 2.29 | 42.9 | 0.068 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Remember to water the plants on Sunday |
| f38 | 0 | 2.33 | 44.6 | 0.076 | 0.0% (0S 0D 0I / 9) | 0.00% | 97.22% | kept | 0/0 | The doctor said to rest for a few days |
| f39 | 0 | 2.14 | 43.0 | 0.074 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The budget for next quarter looks tight |
| f40 | 0 | 2.33 | 44.9 | 0.068 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | I need to renew my passport soon |
| f41 | 0 | 2.31 | 43.5 | 0.070 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | The garden is full of tomatoes this year |
| f42 | 0 | 2.59 | 48.2 | 0.061 | 16.7% (1S 0D 0I / 6) | — | 83.33% | kept | 0/0 | We watched a documentary about Wales |
| f43 | 0 | 1.80 | 93.4 | 0.086 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | The bridge was painted bright red |
| f44 | 0 | 2.38 | 62.4 | 0.073 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Please reply to the email by Thursday |
| f45 | 0 | 2.54 | 47.6 | 0.063 | 0.0% (0S 0D 0I / 6) | 0.00% | 95.83% | kept | 0/0 | The monarch butterfly migrates every fall |
| f46 | 0 | 2.23 | 42.6 | 0.070 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | Nemo is a fish in a famous movie |
| f47 | 0 | 2.64 | 48.4 | 0.061 | 0.0% (0S 0D 0I / 9) | — | 97.22% | kept | 0/0 | The tram stops right in front of the hotel |
| f48 | 0 | 2.16 | 43.7 | 0.075 | 0.0% (0S 0D 0I / 9) | — | 97.22% | kept | 0/0 | Grab a coffee and join us in the lobby |
| f49 | 0 | 2.48 | 43.2 | 0.064 | 14.3% (0S 1D 0I / 7) | 0.00% | 92.86% | kept | 0/0 | The code compiles without any warnings |
| f50 | 0 | 2.29 | 46.3 | 0.069 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Thank you for your patience and support |

## nemotron-en-v2-1120ms-lut46 (`coreml-nemotron-en-v2`, coreml-ane)

model sha `719f2288c6a3272a814a8e7d687ca130cb375746806fd13209175e94810aeb10` · runtime Core ML (ANE encoder, Core ML split decoder) · worker pid(s) 13611 · QoS background · cleanup `off` · status **completed**

| metric | value | n |
|---|---|---|
| takes × passes | 84 |  |
| audio s | 204.1 |  |
| WER-raw | 7.43% | 81/84 |
| CER | 3.75% | 81/84 |
| CWER | 50.70% | 81/84 |
| NER score | 89.61% | 81/84 |
| NER penalty raw / clean / Δ | 61.50 / 61.50 / +0.00 | 81/84 |
| negation errors | 0 |  |
| number errors | 2 |  |
| term recall | 16.67% |  |
| false term insertions | 0 |  |
| first-word recall warm / cold (rapid-start) | — / — | 0/84 / 0/84 |
| first-word recall, all takes (diagnostic) | 86.42% | 81/84 |
| cleanup first-word deletions | 0 |  |
| held takes | — | 0/84 |
| held patch rate | — | 0 patches |
| cleanup p95 | — ms | 0/84 |
| sim key-up → text p50 / p95 / max | 35.4 / 76.3 / 78.2 ms | 84/84 |
| RTF median (RTFx) | 0.053 (19.0×) | 84/84 |
| fallback rate | 0.00% | 84/84 |
| cold load + prewarm | 73565 ms |  |
| peak footprint | 80 MiB |  |
| process-billed energy (rusage, not SoC) | 1751 mJ/min | rusage window |
| worker CPU per audio minute (rusage) | 1.62 s | rusage window |
| worker CPU utilisation (rusage) | 44 % of a core |  |
| SoC energy raw / net (powermetrics) | — / — J/min |  |

| item | pass | audio s | key-up → text ms | RTF | WER | CWER | NER | first word | held | text |
|---|---|---|---|---|---|---|---|---|---|---|
| fillers | 0 | 2.61 | 33.9 | 0.049 | — | — | — | — | 0/0 | Um so I think we should uh ship it on Friday |
| hello | 0 | 0.96 | 71.7 | 0.078 | 0.0% (0S 0D 0I / 2) | — | 87.50% | kept | 0/0 | Hello world |
| vocab-control | 0 | 2.44 | 35.2 | 0.050 | — | — | — | — | 0/0 | Our ghost story kept the kids awake |
| vocabulary | 0 | 2.95 | 73.0 | 0.054 | — | — | — | — | 0/0 | Open a new tab in Ghosty and run the tests |
| t01 | 0 | 2.17 | 32.6 | 0.057 | 25.0% (2S 0D 0I / 8) | 100.00% | 78.12% | kept | 0/0 | I pushed the new parlick bill this morning |
| t02 | 0 | 2.69 | 37.2 | 0.046 | 25.0% (2S 0D 0I / 8) | 100.00% | 78.12% | **lost** | 0/0 | Parlig pastes the text into the focus app |
| t03 | 0 | 2.69 | 39.9 | 0.046 | 22.2% (2S 0D 0I / 9) | 100.00% | 75.00% | kept | 0/0 | Can you open Pali can check the history tab |
| t04 | 0 | 3.12 | 76.1 | 0.052 | 33.3% (2S 0D 1I / 9) | 100.00% | 69.44% | kept | 0/0 | My desktop runs are Maki on an old risen box |
| t05 | 0 | 2.61 | 38.5 | 0.049 | 12.5% (1S 0D 0I / 8) | 100.00% | 84.38% | kept | 0/0 | The Amarke theme switched to a darker palette |
| t06 | 0 | 2.42 | 38.2 | 0.051 | 16.7% (1S 0D 0I / 6) | 100.00% | 79.17% | **lost** | 0/0 | Hitberland crashed again after the update |
| t07 | 0 | 2.91 | 78.1 | 0.057 | 22.2% (1S 0D 1I / 9) | 100.00% | 80.56% | kept | 0/0 | I moved the window rules into the hippro and config |
| t08 | 0 | 2.73 | 36.8 | 0.045 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | Glaido was the first dictation app I tried |
| t09 | 0 | 2.59 | 33.8 | 0.048 | 28.6% (2S 0D 0I / 7) | 100.00% | 67.86% | kept | 0/0 | Ask Leto and Pollock the same question |
| t10 | 0 | 2.79 | 40.1 | 0.045 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | The editor is built on GPUI these days |
| t11 | 0 | 2.39 | 49.4 | 0.060 | 0.0% (0S 0D 0I / 6) | 0.00% | 95.83% | kept | 0/0 | We dropped GPUI for the overlay |
| t12 | 0 | 2.94 | 74.1 | 0.055 | 20.0% (1S 0D 1I / 10) | 300.00% | 67.50% | kept | 0/0 | I left a comment in T three code about the thread |
| t13 | 0 | 3.19 | 76.4 | 0.050 | 22.2% (1S 0D 1I / 9) | 66.67% | 69.44% | **lost** | 0/0 | T three code shows every agent thread in one window |
| t14 | 0 | 2.73 | 38.3 | 0.046 | 28.6% (2S 0D 0I / 7) | 100.00% | 71.43% | kept | 0/0 | Please send the invoice to Christoph Shocket |
| t15 | 0 | 2.35 | 31.9 | 0.052 | 16.7% (1S 0D 0I / 6) | 100.00% | 79.17% | kept | 0/0 | Mister Shockard signed the lease yesterday |
| t16 | 0 | 2.54 | 36.4 | 0.051 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | **lost** | 0/0 | Christoph will review the pull request tonight |
| t17 | 0 | 2.46 | 33.4 | 0.049 | 14.3% (1S 0D 0I / 7) | 100.00% | 82.14% | **lost** | 0/0 | Nematron runs on the neural engine now |
| t18 | 0 | 3.23 | 39.0 | 0.054 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | kept | 0/0 | The nematron encoder takes about ninety milliseconds |
| t19 | 0 | 2.95 | 71.6 | 0.054 | 10.0% (1S 0D 0I / 10) | 100.00% | 87.50% | kept | 0/0 | Open a new tab in Ghosty and run the tests |
| t20 | 0 | 2.47 | 33.6 | 0.051 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | **lost** | 0/0 | Gosti renders the terminal on the GPU |
| t21 | 0 | 2.53 | 40.2 | 0.049 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The mini is only reachable over tailscale |
| t22 | 0 | 2.63 | 35.4 | 0.048 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Tailscale gave the laptop a new address |
| t23 | 0 | 2.60 | 38.4 | 0.049 | 14.3% (1S 0D 0I / 7) | 50.00% | 82.14% | **lost** | 0/0 | Omicron sets up a fresh Ubuntu machine |
| t24 | 0 | 2.73 | 41.6 | 0.046 | 42.9% (3S 0D 0I / 7) | 100.00% | 60.71% | kept | 0/0 | I compare Dharmakab and Amaki last week |
| t25 | 0 | 2.11 | 33.9 | 0.059 | 14.3% (1S 0D 0I / 7) | 33.33% | 82.14% | **lost** | 0/0 | Harleck should never lose the first word |
| t26 | 0 | 2.54 | 38.9 | 0.050 | 25.0% (2S 0D 0I / 8) | 66.67% | 71.88% | **lost** | 0/0 | Hitberland and Gosti both need the new config |
| t27 | 0 | 2.56 | 34.5 | 0.047 | 40.0% (2S 0D 0I / 5) | 66.67% | 55.00% | **lost** | 0/0 | Christoph prefers Nematron for English |
| t28 | 0 | 2.72 | 44.6 | 0.046 | 33.3% (2S 0D 0I / 6) | 100.00% | 58.33% | **lost** | 0/0 | GLADO costs money Parleg is free |
| t29 | 0 | 3.43 | 34.2 | 0.049 | 50.0% (4S 0D 0I / 8) | 100.00% | 59.38% | kept | 0/0 | Restart tail scale before USSH into the mini |
| t30 | 0 | 2.92 | 76.3 | 0.054 | 0.0% (0S 0D 0I / 8) | 0.00% | 93.75% | kept | 0/0 | We tested GPUI and rune side by side |
| f01 | 0 | 1.91 | 77.4 | 0.062 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | I parked the car near the library |
| f02 | 0 | 2.17 | 32.1 | 0.054 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The park was closed for the holiday |
| f03 | 0 | 2.09 | 31.9 | 0.066 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | Let's meet at the coffee shop at noon |
| f04 | 0 | 2.22 | 32.0 | 0.055 | 0.0% (0S 0D 0I / 6) | 0.00% | 95.83% | kept | 0/0 | Christopher sent the report on Friday |
| f05 | 0 | 2.57 | 34.9 | 0.049 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The hyperactive puppy ran across the lawn |
| f06 | 0 | 2.44 | 35.1 | 0.051 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Our ghost story kept the kids awake |
| f07 | 0 | 2.68 | 38.3 | 0.044 | 11.1% (1S 0D 0I / 9) | — | 91.67% | kept | 0/0 | The tale of the comet was visible last night |
| f08 | 0 | 2.38 | 35.8 | 0.052 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | Please scale the image down to half size |
| f09 | 0 | 2.54 | 37.5 | 0.048 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | I glided across the ice without falling |
| f10 | 0 | 2.23 | 31.4 | 0.053 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | We need more memory on the build server |
| f11 | 0 | 2.40 | 33.6 | 0.060 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The marketing team approved the new logo |
| f12 | 0 | 2.39 | 31.7 | 0.050 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Turn left at the second traffic light |
| f13 | 0 | 2.54 | 34.8 | 0.049 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | My sister moved to Amsterdam last year |
| f14 | 0 | 2.44 | 33.5 | 0.050 | 0.0% (0S 0D 0I / 9) | 0.00% | 97.22% | kept | 0/0 | Can you send me the slides before the meeting |
| f15 | 0 | 2.67 | 38.1 | 0.048 | 0.0% (0S 0D 0I / 8) | 0.00% | 96.88% | kept | 0/0 | The weather forecast says it will rain tomorrow |
| f16 | 0 | 2.19 | 32.1 | 0.056 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | I forgot my umbrella at the office |
| f17 | 0 | 2.53 | 32.9 | 0.049 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The code review took longer than expected |
| f18 | 0 | 1.91 | 75.8 | 0.061 | 0.0% (0S 0D 0I / 6) | 0.00% | 95.83% | kept | 0/0 | Three people joined the call late |
| f19 | 0 | 1.99 | 76.3 | 0.066 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | Let's grab lunch after the demo |
| f20 | 0 | 2.63 | 36.4 | 0.049 | 0.0% (0S 0D 0I / 10) | — | 97.50% | kept | 0/0 | The printer on the second floor is out of paper |
| f21 | 0 | 2.04 | 78.2 | 0.060 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | She played the cello at the concert |
| f22 | 0 | 2.12 | 32.0 | 0.056 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | We should ship the update on Monday |
| f23 | 0 | 2.31 | 31.9 | 0.054 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The neural network learned the pattern quickly |
| f24 | 0 | 2.07 | 73.5 | 0.059 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | Write a short note to thank the host |
| f25 | 0 | 2.29 | 32.1 | 0.054 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The train was delayed by twenty minutes |
| f26 | 0 | 2.79 | 55.9 | 0.052 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | My laptop battery lasts about six hours |
| f27 | 0 | 2.27 | 31.3 | 0.054 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The landlord fixed the heater this week |
| f28 | 0 | 1.73 | 39.9 | 0.051 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Please lock the door when you leave |
| f29 | 0 | 1.99 | 75.3 | 0.062 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | The parlor smelled like fresh bread |
| f30 | 0 | 2.29 | 31.5 | 0.053 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | I bought a new pair of running shoes |
| f31 | 0 | 2.31 | 36.4 | 0.055 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The terminal window froze during the build |
| f32 | 0 | 2.14 | 32.3 | 0.057 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Our team won the trivia night again |
| f33 | 0 | 1.99 | 76.3 | 0.059 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | The kitten chased a ball of yarn |
| f34 | 0 | 2.16 | 52.0 | 0.066 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | He cooked pasta with garlic and lemon |
| f35 | 0 | 2.24 | 32.4 | 0.053 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Send the contract to the legal team |
| f36 | 0 | 2.27 | 31.6 | 0.053 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The museum opens at nine on weekends |
| f37 | 0 | 2.29 | 31.8 | 0.053 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Remember to water the plants on Sunday |
| f38 | 0 | 2.33 | 31.8 | 0.051 | 0.0% (0S 0D 0I / 9) | 0.00% | 97.22% | kept | 0/0 | The doctor said to rest for a few days |
| f39 | 0 | 2.14 | 32.2 | 0.057 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | The budget for next quarter looks tight |
| f40 | 0 | 2.33 | 31.9 | 0.053 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | I need to renew my passport soon |
| f41 | 0 | 2.31 | 31.8 | 0.054 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | The garden is full of tomatoes this year |
| f42 | 0 | 2.59 | 54.7 | 0.055 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | We watched a documentary about whales |
| f43 | 0 | 1.80 | 70.5 | 0.067 | 0.0% (0S 0D 0I / 6) | — | 95.83% | kept | 0/0 | The bridge was painted bright red |
| f44 | 0 | 2.38 | 31.7 | 0.051 | 0.0% (0S 0D 0I / 7) | 0.00% | 96.43% | kept | 0/0 | Please reply to the email by Thursday |
| f45 | 0 | 2.54 | 34.9 | 0.049 | 0.0% (0S 0D 0I / 6) | 0.00% | 91.67% | kept | 0/0 | The Monarch butterfly migrates every fall |
| f46 | 0 | 2.23 | 32.0 | 0.055 | 0.0% (0S 0D 0I / 8) | — | 96.88% | kept | 0/0 | Nemo is a fish in a famous movie |
| f47 | 0 | 2.64 | 36.6 | 0.047 | 0.0% (0S 0D 0I / 9) | — | 97.22% | kept | 0/0 | The tram stops right in front of the hotel |
| f48 | 0 | 2.16 | 31.7 | 0.058 | 0.0% (0S 0D 0I / 9) | — | 97.22% | kept | 0/0 | Grab a coffee and join us in the lobby |
| f49 | 0 | 2.48 | 31.3 | 0.049 | 14.3% (0S 1D 0I / 7) | 0.00% | 92.86% | kept | 0/0 | The code compiles without any warnings |
| f50 | 0 | 2.29 | 30.9 | 0.061 | 0.0% (0S 0D 0I / 7) | — | 96.43% | kept | 0/0 | Thank you for your patience and support |
